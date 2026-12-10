//! The terminal commands against a fake Rex server: what each command sends in Rex's words, what the answer looks
//! like, and what is refused before anything is sent.
//!
//! Nothing here starts a real Rex, and every id and name is made up. The real server is checked by
//! `commands_rex_live.rs`.
#![cfg(all(unix, feature = "rex"))]

mod rexcommon;

use std::time::Duration;

use dogr_shell::commands::{
    Command, CommandName, ExecJob, Key, KeyCode, LayoutAction, LayoutPlacement, LayoutResult,
    LayoutSide, MachineAdd, ReadKind, ReadScope, Reply, Terminals, WaitReason, WaitSpec,
};
use dogr_shell::live::{StartOptions, Terminal};
use dogr_shell::rex::RexLive;
use dogr_shell::{
    ActivityState, Axis, CallOptions, ConnectionId, ErrorKind, Limits, LinkState, MachineId,
    Origin, PaneId, ReadFile, ScopedMachineId,
};
use rexcommon::{Answer, FakeRex, open_with};
use serde_json::{Value, json};

/// What `session.list_blocks` answers for `session:1`: the blocks it holds.
type Blocks = std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>;

/// A block entry as the view and the list carry it.
///
/// * `id` - the block's id.
fn block(id: &str) -> Value {
    json!({
        "block_id": id, "label": id, "creator_name": "com.superlogical.terminal",
        "flavor": "com.superlogical.terminal.shell", "host_id": "host-1"
    })
}

/// A session view with one window that holds one block.
///
/// * `block_id` - the block.
fn view(block_id: &str) -> Value {
    json!({
        "revision": 1, "session_id": "session:1", "label": "work",
        "active_window_id": "window:1",
        "windows": [{
            "window_id": "window:1", "label": "window:1", "focused_block_id": block_id,
            "layers": [{
                "layer_id": "layer:1", "kind": "tiled", "bounds": [0, 0, 1, 1],
                "layout": {"rect": [0, 0, 1, 1], "block_id": block_id},
                "blocks": [block(block_id)]
            }]
        }]
    })
}

/// Starts a fake server with one session, `session:1`, that holds one block, `block:l`, and opens a [`RexLive`].
///
/// Returns the connection's fake (to read what was sent), the shared block list of `session:1` (a test empties it
/// to play a killed terminal) and the live connection.
fn start() -> (FakeRex, Blocks, RexLive) {
    let blocks: Blocks = std::sync::Arc::new(std::sync::Mutex::new(vec!["block:l"]));
    let answers = blocks.clone();
    // How often the blocks that change over time were looked at: `block:fades` is there for two looks and then gone,
    // `block:talks` prints `ready` from its third reading on.
    let mut fades_looks = 0;
    let mut talks_reads = 0;
    let (connection, fake) = open_with(
        move |method: &str, payload: &Value| match method {
            "session.attach_all" => Answer::Ok(json!({"sessions": []})),
            "session.list" => Answer::Ok(json!({"sessions": [
                {"session_id": "session:1", "label": "work"}]})),
            "session.view" => Answer::Ok(view("block:l")),
            // The host list: one other server, one that is this server itself (its `host_id` is the fake's
            // `host-1`, so the list must skip it) and one whose endpoints are not set yet.
            "hosts.list" => Answer::Ok(json!({"hosts": [
                {"id": "host:a", "label": "studio",
                 "endpoints": ["studio.example.test", "unix:///tmp/studio.sock"]},
                {"id": "host:me", "label": "this one", "host_id": "host-1", "endpoints": ["127.0.0.1"]},
                {"id": "host:c", "label": "unset", "endpoints": null}
            ], "hash": "h1"})),
            // Adding a host: a label that is taken is a conflict (the real server compares ignoring case), and the
            // answer is the stored record with the id the server made.
            "hosts.put" if payload["host"]["label"].as_str() == Some("studio") => Answer::Err {
                status: 409,
                code: "conflict",
                message: "the label \"studio\" is already used by the host at studio.example.test",
            },
            // A put that carries an id replaces that host and keeps the id; one with no id makes a new host. The
            // label `ghost` is a host that went between the list and the put: the server then adds a new one.
            "hosts.put" => Answer::Ok(json!({"host": {
                "label": payload["host"]["label"], "endpoints": payload["host"]["endpoints"],
                "id": if payload["host"]["label"] == "ghost" {
                    json!("host:stray")
                } else {
                    payload["host"].get("id").cloned().unwrap_or_else(|| json!("host:new"))
                }}, "hash": "h2"})),
            // Removing a host: one that went in the meantime is `removed: false`, not an error.
            "hosts.remove" => Answer::Ok(json!({
                "removed": payload["id"] != "host:c", "hash": "h3"})),
            "session.list_blocks" => {
                let held = answers.lock().unwrap();
                let mut entries: Vec<Value> = held.iter().map(|id| block(id)).collect();
                for entry in &mut entries {
                    entry["placement"] = json!("placed");
                }
                // The session of the payload must be the one asked for.
                assert_eq!(payload["session_id"], "session:1");
                Answer::Ok(json!({ "blocks": entries }))
            }
            "session.create" => Answer::Ok(json!({
                "session_id": "session:9", "initial_windows": [{"block_ids": ["block:9"]}]
            })),
            // The layout calls: a split starts `block:new`, a new window is `window:2` with `block:win`.
            "session.new_split" => Answer::Ok(json!({"block_ids": ["block:new"]})),
            "session.new_window" => {
                Answer::Ok(json!({"window_id": "window:2", "block_ids": ["block:win"]}))
            }
            // The text of a terminal. The block named `block:long` answers in three parts and `block:stuck` stops
            // after the first, so a test can tell the reading loop from a single answer.
            "com.superlogical.terminal.format" => Answer::Ok(match payload["block_id"].as_str() {
                Some("block:long" | "block:stuck") => {
                    json!({"content": "AAAA", "id": 7, "eof": false})
                }
                Some("block:talks") => {
                    talks_reads += 1;
                    let text = if talks_reads < 3 { "one" } else { "one\nready" };
                    json!({"content": text, "eof": true})
                }
                Some("block:shows") => json!({"content": "ready", "eof": true}),
                _ => json!({"content": "one\ntwo", "eof": true}),
            }),
            "com.superlogical.terminal.blob_read" => Answer::Ok(
                match (
                    payload["block_id"].as_str(),
                    payload["args"]["offset"].as_u64(),
                ) {
                    (Some("block:stuck"), _) => json!({"data": "", "eof": false}),
                    (_, Some(4)) => json!({"data": "BBBB", "eof": false}),
                    _ => json!({"data": "CC", "eof": true}),
                },
            ),
            "com.superlogical.terminal.title" => Answer::Ok(json!({"title": "zsh"})),
            "com.superlogical.terminal.pwd" => Answer::Ok(json!({"pwd": "/w"})),
            "com.superlogical.terminal.process" => Answer::Ok(json!({"last_exit": null})),
            // What the program is doing. `block:l` reports nothing, so its activity is unknown.
            "com.superlogical.terminal.program_status" => match payload["block_id"].as_str() {
                Some("block:idle") => Answer::Ok(json!({"records": [{"state": "idle"}]})),
                Some("block:busy") => Answer::Ok(json!({"records": [{"state": "working"}]})),
                Some("block:gone") => Answer::Err {
                    status: 404,
                    code: "not_found",
                    message: "no such block",
                },
                Some("block:fades") => {
                    fades_looks += 1;
                    if fades_looks > 2 {
                        Answer::Err {
                            status: 404,
                            code: "not_found",
                            message: "no such block",
                        }
                    } else {
                        Answer::Ok(json!({"records": [{"state": "working"}]}))
                    }
                }
                _ => Answer::Ok(json!({"records": []})),
            },
            "com.superlogical.terminal.size" => {
                Answer::Ok(json!({"columns": 80, "rows": 24, "owner": null, "desired": []}))
            }
            other => rexcommon::std_answer(other, payload),
        },
        Limits::default(),
    );
    (
        fake,
        blocks,
        RexLive::new(connection, ConnectionId::new("c1")),
    )
}

/// Calls that fail fast when the fake stays silent.
fn quick() -> CallOptions {
    CallOptions::with_timeout(Duration::from_secs(5))
}

/// The payloads of the calls to one method, in order.
///
/// * `fake` - the fake server.
/// * `method` - the method name.
fn sent(fake: &FakeRex, method: &str) -> Vec<Value> {
    fake.requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == method)
        .map(|(_, p)| p.clone())
        .collect()
}

/// The terminal `block:l` of `session:1`.
fn terminal(live: &RexLive) -> Terminal {
    live.terminal("rex:session:1/block:l").unwrap()
}

/// A Rex address is `<session>/<block>`; another backend's address and malformed text are refused.
// TEST:commands_rex[a_terminal_address_is_read_from_text]
#[test]
fn a_terminal_address_is_read_from_text() {
    let (_fake, _blocks, live) = start();
    let expected = Terminal::Rex {
        session: "session:1".into(),
        block: "block:l".into(),
    };
    assert_eq!(live.terminal("rex:session:1/block:l").unwrap(), expected);
    assert_eq!(live.terminal("session:1/block:l").unwrap(), expected);
    assert_eq!(expected.to_string(), "rex:session:1/block:l");
    for bad in [
        "",
        "rex:",
        "rex:session:1",
        "rex:/block:l",
        "rex:session:1/",
        "herdr:t1",
        "herdr:box/t1",
        "t1",
        "a/b/c",
        "a/b c",
    ] {
        let error = live.terminal(bad).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol, "{bad:?}");
    }
}

/// Every supported command goes through `execute` and arrives as Rex's own calls; the answers name the command.
// TEST:commands_rex[every_command_is_answered_by_a_fake_rex]
#[test]
fn every_command_is_answered_by_a_fake_rex() {
    let (fake, blocks, live) = start();
    let t = terminal(&live);
    let run = |command: Command| live.execute(&command, quick()).unwrap();

    let Reply::Ls(entries) = run(Command::Ls) else {
        panic!("not a list")
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, "rex:session:1/block:l");
    assert_eq!(entries[0].address, t);
    let Reply::Get(entry) = run(Command::Get {
        terminal: t.clone(),
    }) else {
        panic!("not an entry")
    };
    assert_eq!(entry.pane.id.0.native, "block:l");

    let Reply::Run(started) = run(Command::Run {
        options: StartOptions::new(),
    }) else {
        panic!("not a terminal")
    };
    assert_eq!(started.to_string(), "rex:session:9/block:9");

    // A paste, then Enter.
    assert_eq!(
        run(Command::Send {
            terminal: t.clone(),
            text: "ls -l".into(),
            submit: true
        }),
        Reply::Send
    );
    let events = sent(&fake, "block.event");
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0],
        json!({"session_id": "session:1", "block_id": "block:l",
               "event": {"type": "paste", "payload": {"text": "ls -l"}}})
    );
    assert_eq!(events[1]["event"]["type"], "key");
    assert_eq!(
        events[1]["event"]["payload"],
        Key::plain(KeyCode::Enter).rex_event()
    );

    // One key event per key, in order.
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
    let events = sent(&fake, "block.event");
    assert_eq!(events.len(), 4);
    assert_eq!(events[2]["event"]["payload"]["key"], "key_c");
    assert_eq!(events[2]["event"]["payload"]["mods"], "ctrl");
    assert_eq!(events[3]["event"]["payload"]["key"], "arrow_left");
    assert_eq!(events[3]["event"]["payload"]["mods"], "shift");

    // `kill` closes the block and nothing else.
    assert_eq!(
        run(Command::Kill {
            terminal: t.clone()
        }),
        Reply::Kill
    );
    assert_eq!(
        sent(&fake, "block.close"),
        [json!({"session_id": "session:1", "block_id": "block:l"})]
    );
    assert!(sent(&fake, "session.destroy").is_empty());

    // `wait` goes through `execute` too: an idle terminal ends a wait for `idle` at the first look.
    let Reply::Wait(wait) = run(Command::Wait {
        terminal: live.terminal("rex:session:1/block:idle").unwrap(),
        spec: spec(vec![ActivityState::Idle], None, 5_000),
    }) else {
        panic!("not a wait")
    };
    assert_eq!(wait.reason, WaitReason::State);

    // `rm` removes what is left: the session, once it holds nothing.
    blocks.lock().unwrap().clear();
    assert_eq!(run(Command::Rm { terminal: t }), Reply::Rm);
    assert_eq!(
        sent(&fake, "session.destroy"),
        [json!({"session_id": "session:1"})]
    );
}

/// `read` asks for the text once, in the words Rex knows, and gives the whole scrollback.
// TEST:commands_rex[read_gives_the_text_of_one_answer]
#[test]
fn read_gives_the_text_of_one_answer() {
    let (fake, _blocks, live) = start();
    let t = terminal(&live);
    for scope in [ReadScope::Default, ReadScope::All] {
        let Reply::Read(read) = live
            .execute(
                &Command::Read {
                    terminal: t.clone(),
                    scope,
                },
                quick(),
            )
            .unwrap()
        else {
            panic!("not a text")
        };
        assert_eq!(read.text, "one\ntwo");
        assert_eq!(read.kind, ReadKind::All);
        assert!(read.complete && read.note.is_none());
    }
    let asked = sent(&fake, "com.superlogical.terminal.format");
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0]["session_id"], "session:1");
    assert_eq!(asked[0]["block_id"], "block:l");
    assert_eq!(asked[0]["args"]["format"], "text");
    assert_eq!(asked[0]["args"]["trim"], true);
    // No second call when the first held everything.
    assert!(sent(&fake, "com.superlogical.terminal.blob_read").is_empty());
}

/// A long text comes back in parts that are read from the stored result, each from where the last one ended, and a
/// part that makes no progress ends the read with an error instead of looping.
// TEST:commands_rex[read_collects_a_long_text_in_parts]
#[test]
fn read_collects_a_long_text_in_parts() {
    let (fake, _blocks, live) = start();
    let long = live.terminal("rex:session:1/block:long").unwrap();
    let read = live.read(&long, ReadScope::Default, quick()).unwrap();
    assert_eq!(read.text, "AAAABBBBCC");
    let parts = sent(&fake, "com.superlogical.terminal.blob_read");
    let offsets: Vec<u64> = parts
        .iter()
        .map(|p| p["args"]["offset"].as_u64().unwrap())
        .collect();
    assert_eq!(
        offsets,
        [4, 8],
        "each part starts where the text so far ends"
    );
    assert!(parts.iter().all(|p| p["args"]["id"] == 7));

    let stuck = live.terminal("rex:session:1/block:stuck").unwrap();
    let error = live.read(&stuck, ReadScope::All, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
}

/// A spec for a wait.
///
/// * `states` - the activities that end it.
/// * `output` - the text that ends it.
/// * `timeout_ms` - the limit.
fn spec(states: Vec<ActivityState>, output: Option<&str>, timeout_ms: u64) -> WaitSpec {
    WaitSpec {
        states,
        output: output.map(str::to_owned),
        timeout_ms,
    }
}

/// A terminal that goes away ends the wait with `Exit` and no exit code (Rex does not say how a program ended); a
/// terminal that is not there at the start is a wrong address and stays an error.
// TEST:commands_rex[wait_ends_when_the_terminal_is_gone]
#[test]
fn wait_ends_when_the_terminal_is_gone() {
    let (fake, _blocks, live) = start();
    let fades = live.terminal("rex:session:1/block:fades").unwrap();
    let outcome = live.wait(&fades, &WaitSpec::exit(), quick()).unwrap();
    assert_eq!(outcome.reason, WaitReason::Exit);
    assert_eq!(outcome.exit_code, None);
    assert_eq!(outcome.signal, None);
    // The last activity it had is kept: it was working when it ended.
    assert_eq!(outcome.state, Some(ActivityState::Working));
    assert_eq!(
        sent(&fake, "com.superlogical.terminal.program_status").len(),
        3
    );

    let gone = live.terminal("rex:session:1/block:gone").unwrap();
    let error = live.wait(&gone, &WaitSpec::exit(), quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);
}

/// An activity that already holds ends the wait at the first look, and an activity nobody reports never does.
// TEST:commands_rex[wait_looks_at_an_activity_that_already_holds]
#[test]
fn wait_looks_at_an_activity_that_already_holds() {
    let (fake, _blocks, live) = start();
    let idle = live.terminal("rex:session:1/block:idle").unwrap();
    let outcome = live
        .wait(
            &idle,
            &spec(vec![ActivityState::Done, ActivityState::Idle], None, 5_000),
            quick(),
        )
        .unwrap();
    assert_eq!(outcome.reason, WaitReason::State);
    assert_eq!(outcome.state, Some(ActivityState::Idle));
    assert_eq!(
        sent(&fake, "com.superlogical.terminal.program_status").len(),
        1
    );
    // A busy terminal is not idle: the wait runs to its limit and reports the activity it last saw.
    let busy = live.terminal("rex:session:1/block:busy").unwrap();
    let outcome = live
        .wait(&busy, &spec(vec![ActivityState::Idle], None, 600), quick())
        .unwrap();
    assert_eq!(outcome.reason, WaitReason::Timeout);
    assert_eq!(outcome.state, Some(ActivityState::Working));
}

/// A text counts only when it is printed after the wait began: what the terminal already shows does not end it, and
/// the reading is repeated until the text comes.
// TEST:commands_rex[wait_sees_a_text_printed_after_it_started]
#[test]
fn wait_sees_a_text_printed_after_it_started() {
    let (fake, _blocks, live) = start();
    let talks = live.terminal("rex:session:1/block:talks").unwrap();
    let outcome = live
        .wait(&talks, &spec(vec![], Some("ready"), 20_000), quick())
        .unwrap();
    assert_eq!(outcome.reason, WaitReason::Output);
    assert!(sent(&fake, "com.superlogical.terminal.format").len() >= 3);
    // `block:shows` has the text from the start and never prints it again.
    let shows = live.terminal("rex:session:1/block:shows").unwrap();
    let outcome = live
        .wait(&shows, &spec(vec![], Some("ready"), 1_000), quick())
        .unwrap();
    assert_eq!(outcome.reason, WaitReason::Timeout);
}

/// The limit is an answer, not an error; a request that cannot be waited for is refused and nothing is sent; a
/// terminal of herdr-core is refused.
// TEST:commands_rex[wait_gives_up_at_its_limit]
#[test]
fn wait_gives_up_at_its_limit() {
    let (fake, _blocks, live) = start();
    let t = terminal(&live);
    let started = std::time::Instant::now();
    let outcome = live.wait(&t, &spec(vec![], None, 700), quick()).unwrap();
    assert_eq!(outcome.reason, WaitReason::Timeout);
    assert_eq!(outcome.state, Some(ActivityState::Unknown));
    assert!(outcome.waited_ms >= 700 && started.elapsed() < Duration::from_secs(5));

    let looks = sent(&fake, "com.superlogical.terminal.program_status").len();
    let working = spec(vec![ActivityState::Working], None, 700);
    assert_eq!(
        live.wait(&t, &working, quick()).unwrap_err().kind,
        ErrorKind::Protocol
    );
    let herdr = Terminal::Herdr(PaneId::new(
        ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new("core-1")),
        "t1",
    ));
    assert_eq!(
        live.wait(&herdr, &WaitSpec::exit(), quick())
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        sent(&fake, "com.superlogical.terminal.program_status").len(),
        looks
    );
    assert!(live.supports(CommandName::Wait));

    // A cancelled wait ends with `Cancelled` at the next look.
    let token = dogr_shell::CancelToken::new();
    token.cancel();
    let error = live
        .wait(&t, &spec(vec![], None, 60_000), quick().with_cancel(token))
        .unwrap_err();
    assert!(matches!(error.kind, ErrorKind::Cancelled));
}

/// Rex cannot cut history, so a number of lines is refused and nothing is sent; a terminal of herdr-core is refused
/// the same way.
// TEST:commands_rex[read_refuses_history_lines]
#[test]
fn read_refuses_history_lines() {
    let (fake, _blocks, live) = start();
    let t = terminal(&live);
    let error = live.read(&t, ReadScope::Lines(20), quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    let herdr = Terminal::Herdr(PaneId::new(
        ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new("core-1")),
        "t1",
    ));
    let error = live.read(&herdr, ReadScope::Default, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(sent(&fake, "com.superlogical.terminal.format").is_empty());
    assert!(live.supports(CommandName::Read));
}

/// `rm` never ends a session that still holds a terminal: not the terminal asked about, and not a neighbor.
// TEST:commands_rex[rm_refuses_a_session_that_still_holds_terminals]
#[test]
fn rm_refuses_a_session_that_still_holds_terminals() {
    let (fake, blocks, live) = start();
    let t = terminal(&live);
    // The terminal itself still runs.
    let error = live.rm(&t, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    // It is gone, but another one is in the session.
    *blocks.lock().unwrap() = vec!["block:other"];
    let error = live.rm(&t, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert!(sent(&fake, "session.destroy").is_empty());
}

/// Rex has no labels, no keep setting and no smart interrupt: the commands say so and send nothing.
// TEST:commands_rex[label_keep_and_interrupt_are_unsupported]
#[test]
fn label_keep_and_interrupt_are_unsupported() {
    let (fake, _blocks, live) = start();
    let t = terminal(&live);
    for command in [
        CommandName::Label,
        CommandName::Keep,
        CommandName::Interrupt,
    ] {
        assert!(!live.supports(command), "{command}");
    }
    for command in [
        CommandName::Ls,
        CommandName::Run,
        CommandName::Kill,
        CommandName::Send,
        CommandName::Keys,
    ] {
        assert!(live.supports(command), "{command}");
    }
    let calls = [
        Command::Label {
            terminal: t.clone(),
            labels: vec![("a".into(), "1".into())],
        },
        Command::Keep {
            terminal: t.clone(),
            keep: true,
        },
        Command::Interrupt { terminal: t },
    ];
    for command in calls {
        let error = live.execute(&command, quick()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
    }
    assert!(sent(&fake, "block.event").is_empty());
}

/// The machine list of Rex is its host list (D35): the server itself first and connected, then every other entry as an
/// address book entry with its addresses and no link state. One `hosts.list` call goes on the wire, and the server's
/// own entry in the list is not shown twice.
// TEST:commands_rex[the_host_list_is_the_machine_list]
#[test]
fn the_host_list_is_the_machine_list() {
    let (fake, _blocks, live) = start();
    assert!(live.supports(CommandName::MachineLs));
    let Reply::MachineLs(entries) = live.execute(&Command::MachineLs, quick()).unwrap() else {
        panic!("not a machine list")
    };
    assert_eq!(sent(&fake, "hosts.list").len(), 1);
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    assert_eq!(entries[0].id, "host-1");
    assert_eq!(entries[0].origin, Origin::Host);
    assert_eq!(entries[0].link, Some(LinkState::Connected));
    assert_eq!(entries[1].name, "studio");
    assert_eq!(entries[1].origin, Origin::AddressBook);
    assert_eq!(entries[1].link, None);
    assert_eq!(
        entries[1].endpoints,
        ["studio.example.test", "unix:///tmp/studio.sock"]
    );
    assert_eq!(entries[2].name, "unset");
    assert!(entries[2].endpoints.is_empty());
}

/// Rex has no file reads, no documents (D34), no programs run beside its terminals (D38), no file puts (D40) and no
/// file edits (D41) and no file writes (D42): the commands say so, and nothing about them goes on the wire.
// TEST:commands_rex[files_and_documents_are_unsupported]
#[test]
fn files_and_documents_are_unsupported() {
    let (fake, _blocks, live) = start();
    for command in [
        CommandName::FileRead,
        CommandName::DocGet,
        CommandName::DocSet,
        CommandName::Exec,
        CommandName::Put,
        CommandName::FileEdit,
        CommandName::FileWrite,
    ] {
        assert!(!live.supports(command), "{command}");
    }
    let calls = [
        // Rex runs programs only inside its terminals, so a program run beside them has no way (D38).
        Command::Exec {
            on: None,
            job: ExecJob {
                argv: vec!["true".into()],
                ..ExecJob::default()
            },
        },
        Command::FileRead {
            on: None,
            file: ReadFile {
                path: "/etc/motd".into(),
                cwd: None,
                offset: None,
                limit: None,
            },
        },
        Command::DocGet {
            on: None,
            name: "notes".into(),
        },
        Command::DocSet {
            on: None,
            name: "notes".into(),
            version: 0,
            value: serde_json::json!({"a": 1}),
        },
        Command::Put {
            terminal: terminal(&live),
            name: "shot.png".into(),
            data_base64: "AAEC".into(),
        },
        Command::FileEdit {
            on: None,
            edit: dogr_shell::EditFile {
                path: "/etc/motd".into(),
                cwd: None,
                edits: vec![dogr_shell::TextEdit {
                    old: "a".into(),
                    new: "b".into(),
                }],
            },
        },
        Command::file_write(
            None,
            dogr_shell::WriteFile {
                path: "/tmp/out.bin".into(),
                replace: true,
                ..dogr_shell::WriteFile::default()
            },
            b"a",
        ),
    ];
    let before = fake.requests.lock().unwrap().len();
    for command in calls {
        let error = live.execute(&command, quick()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{command:?}");
    }
    assert_eq!(
        fake.requests.lock().unwrap().len(),
        before,
        "a refused command sent something"
    );
}

/// A send without Enter pastes and presses nothing else; an empty key list and a terminal of herdr-core are
/// refused before the wire.
// TEST:commands_rex[send_without_submit_sends_only_the_paste, a_keys_command_without_keys_is_refused]
#[test]
fn small_refusals_and_the_paste_alone() {
    let (fake, _blocks, live) = start();
    let t = terminal(&live);
    live.send(&t, "abc", false, quick()).unwrap();
    let events = sent(&fake, "block.event");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"]["type"], "paste");

    let error = live.keys(&t, &[], quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);

    let herdr = Terminal::Herdr(PaneId::new(
        ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new("core-1")),
        "t1",
    ));
    for result in [
        live.kill(&herdr, quick()),
        live.rm(&herdr, quick()),
        live.send(&herdr, "x", true, quick()),
        live.keys(&herdr, &[Key::plain(KeyCode::Enter)], quick()),
    ] {
        assert_eq!(result.unwrap_err().kind, ErrorKind::Unsupported);
    }
    assert_eq!(sent(&fake, "block.event").len(), 1, "nothing else was sent");
}

/// The terminal `block` of `session:1`.
///
/// * `live` - the connection that reads the address.
/// * `block` - the block id.
fn block_terminal(live: &RexLive, block: &str) -> Terminal {
    live.terminal(&format!("rex:session:1/{block}")).unwrap()
}

/// Every change of the arrangement sends the one call Rex has for it, with the ids of its terminals, and answers
/// what it made.
// TEST:commands_rex[layout_changes_are_made_and_checked]
#[test]
fn layout_changes_are_made_and_checked() {
    let (fake, _blocks, live) = start();
    let t = terminal(&live);
    let other = block_terminal(&live, "block:o");
    assert!(live.supports(CommandName::Layout));

    // A split below the anchor: the answer is the new terminal, in the anchor's session.
    let split = Command::Layout {
        action: LayoutAction::Split {
            anchor: t.clone(),
            placement: LayoutPlacement {
                axis: Axis::Vertical,
                side: LayoutSide::After,
                ratio: Some(0.25),
            },
        },
    };
    match live.execute(&split, quick()).unwrap() {
        Reply::Layout(LayoutResult::Split { terminal }) => {
            assert_eq!(terminal.to_string(), "rex:session:1/block:new");
        }
        other => panic!("{other:?}"),
    }
    let calls = sent(&fake, "session.new_split");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["session_id"], "session:1");
    assert_eq!(calls[0]["anchor_id"], "block:l");
    assert_eq!(calls[0]["side"], "after");

    // A move names the terminal and the anchor; nothing is started.
    let moved = Command::Layout {
        action: LayoutAction::Move {
            terminal: other.clone(),
            anchor: t.clone(),
            placement: LayoutPlacement {
                axis: Axis::Horizontal,
                side: LayoutSide::Before,
                ratio: None,
            },
        },
    };
    let reply = live.execute(&moved, quick()).unwrap();
    assert_eq!(reply, Reply::Layout(LayoutResult::Move));
    assert!(reply_started(&reply).is_none());
    let calls = sent(&fake, "session.move_block");
    assert_eq!(calls[0]["block_id"], "block:o");
    assert_eq!(calls[0]["anchor_block_id"], "block:l");
    assert_eq!(calls[0]["side"], "before");

    // A swap and a border.
    let swap = LayoutAction::Swap {
        first: t.clone(),
        second: other.clone(),
    };
    assert_eq!(live.layout(&swap, quick()).unwrap(), LayoutResult::Swap);
    let calls = sent(&fake, "session.swap_blocks");
    assert_eq!(calls[0]["block_id"], "block:l");
    assert_eq!(calls[0]["other_block_id"], "block:o");

    let resize = LayoutAction::Resize {
        before: t.clone(),
        after: other,
        axis: Axis::Horizontal,
        ratio: 0.5,
    };
    assert_eq!(live.layout(&resize, quick()).unwrap(), LayoutResult::Resize);
    let calls = sent(&fake, "session.resize_pane");
    assert_eq!(calls[0]["before_block_id"], "block:l");
    assert_eq!(calls[0]["after_block_id"], "block:o");

    // A new window answers its id and its terminal, which the caller may record as made.
    let window = live
        .layout(&LayoutAction::NewWindow { terminal: t }, quick())
        .unwrap();
    match &window {
        LayoutResult::NewWindow { window, terminal } => {
            assert_eq!(window, "window:2");
            assert_eq!(terminal.to_string(), "rex:session:1/block:win");
        }
        other => panic!("{other:?}"),
    }
    assert!(window.started().is_some());
    // It is added without becoming the window another client looks at.
    assert_eq!(sent(&fake, "session.new_window")[0]["focus"], false);
}

/// The terminal a reply started, when it started one.
///
/// * `reply` - the reply of a command.
fn reply_started(reply: &Reply) -> Option<&Terminal> {
    match reply {
        Reply::Layout(result) => result.started(),
        _ => None,
    }
}

/// What cannot be arranged is refused before anything is sent: terminals of two sessions, one terminal twice, a
/// ratio outside 0 to 1, and a terminal of the other backend.
// TEST:commands_rex[layout_refuses_what_cannot_be_arranged_before_any_call]
#[test]
fn layout_refuses_what_cannot_be_arranged_before_any_call() {
    let (fake, _blocks, live) = start();
    let t = terminal(&live);
    let elsewhere = live.terminal("rex:session:2/block:z").unwrap();
    let place = LayoutPlacement {
        axis: Axis::Horizontal,
        side: LayoutSide::After,
        ratio: None,
    };

    let refused = [
        // Two sessions.
        LayoutAction::Swap {
            first: t.clone(),
            second: elsewhere,
        },
        // One terminal twice.
        LayoutAction::Move {
            terminal: t.clone(),
            anchor: t.clone(),
            placement: place,
        },
        LayoutAction::Swap {
            first: t.clone(),
            second: t.clone(),
        },
        // A ratio outside the range, in a split and in a border.
        LayoutAction::Split {
            anchor: t.clone(),
            placement: LayoutPlacement {
                ratio: Some(1.5),
                ..place
            },
        },
        LayoutAction::Resize {
            before: t.clone(),
            after: block_terminal(&live, "block:o"),
            axis: Axis::Vertical,
            ratio: 0.0,
        },
    ];
    for action in &refused {
        let error = live.layout(action, quick()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol, "{action:?}");
    }

    // A terminal of herdr-core is not Rex's.
    let herdr = Terminal::Herdr(PaneId::new(
        ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new("core-1")),
        "t1",
    ));
    let error = live
        .layout(&LayoutAction::NewWindow { terminal: herdr }, quick())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);

    for method in [
        "session.new_split",
        "session.move_block",
        "session.swap_blocks",
        "session.resize_pane",
        "session.new_window",
    ] {
        assert!(sent(&fake, method).is_empty(), "{method}");
    }
}

/// A host is renamed by its name or its id: the put carries the id and every field the list gave, so the server
/// replaces that one host; a taken label is a conflict of the kind `NameTaken`; a host that went in the meantime is
/// not found and the one the server added by mistake is taken out again; the server itself is refused.
// TEST:commands_rex[a_host_is_renamed]
#[test]
fn a_host_is_renamed() {
    let (fake, _blocks, live) = start();
    assert!(live.supports(CommandName::MachineRename));
    let Reply::MachineRename(renamed) = live
        .execute(
            &Command::MachineRename {
                machine: "studio".into(),
                name: "shelf".into(),
            },
            quick(),
        )
        .unwrap()
    else {
        panic!("not a rename")
    };
    assert_eq!(
        (renamed.id.as_str(), renamed.name.as_str()),
        ("host:a", "shelf")
    );
    assert_eq!(renamed.origin, Origin::AddressBook);
    assert_eq!(
        sent(&fake, "hosts.put"),
        [json!({"host": {"id": "host:a", "label": "shelf",
            "endpoints": ["studio.example.test", "unix:///tmp/studio.sock"]}})],
        "the id goes with it, so the server replaces the host instead of adding one"
    );
    // By the id as well.
    let again = live.machine_rename("host:a", "pier", quick()).unwrap();
    assert_eq!(again.id, "host:a");

    // A label another host has is refused by the server: a conflict that says which kind.
    let taken = live
        .machine_rename("host:a", "studio", quick())
        .unwrap_err();
    assert_eq!(taken.kind, ErrorKind::Conflict);
    assert_eq!(taken.action, Some(dogr_shell::ActionRequired::NameTaken));

    // The server put a new host where the old one was: that one is removed again and the rename is not found.
    let stray = live.machine_rename("host:a", "ghost", quick()).unwrap_err();
    assert_eq!(stray.kind, ErrorKind::NotFound);
    assert_eq!(
        sent(&fake, "hosts.remove"),
        [json!({"id": "host:stray"})],
        "only the host the put made is removed"
    );

    // Refused before any put: an empty or too long name, the server itself, and a host nobody listed.
    let before = sent(&fake, "hosts.put").len();
    for name in ["", "  ", &"x".repeat(65)] {
        let error = live.machine_rename("studio", name, quick()).unwrap_err();
        assert_eq!(
            error.action,
            Some(dogr_shell::ActionRequired::InvalidInput),
            "{name:?}"
        );
    }
    assert_eq!(
        live.machine_rename("host-1", "x", quick())
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        live.machine_rename("nobody", "x", quick())
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    assert_eq!(sent(&fake, "hosts.put").len(), before);
}

/// A host is added by name and addresses and removed by the name or the id that `machine ls` shows: `hosts.put` never
/// carries an id (so it cannot overwrite), a taken label is a conflict of the kind `NameTaken`, a host that vanished
/// between the list and the removal is not found, and the server's own entry is refused.
// TEST:commands_rex[a_host_is_added_and_removed]
#[test]
fn a_host_is_added_and_removed() {
    let (fake, _blocks, live) = start();
    assert!(live.supports(CommandName::MachineAdd));
    assert!(live.supports(CommandName::MachineRm));
    assert!(
        !live.supports(CommandName::MachineConnect),
        "a Rex client dials a host itself"
    );

    let Reply::MachineAdd(added) = live
        .execute(
            &Command::MachineAdd {
                add: MachineAdd {
                    name: Some("lab".into()),
                    endpoints: vec!["lab.example.test".into(), "10.0.0.7".into()],
                    ..MachineAdd::default()
                },
            },
            quick(),
        )
        .unwrap()
    else {
        panic!("not an add")
    };
    assert_eq!(
        (added.id.as_str(), added.name.as_str()),
        ("host:new", "lab")
    );
    assert_eq!(added.origin, Origin::AddressBook);
    assert_eq!(added.endpoints, ["lab.example.test", "10.0.0.7"]);
    assert_eq!(
        sent(&fake, "hosts.put"),
        [json!({"host": {"label": "lab", "endpoints": ["lab.example.test", "10.0.0.7"]}})],
        "no id goes with a new host, so the server cannot take it for a replacement"
    );

    // A label that is in use stays a conflict and says which kind.
    let taken = live
        .machine_add(
            &MachineAdd {
                name: Some("studio".into()),
                endpoints: vec!["x.example.test".into()],
                ..MachineAdd::default()
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(taken.kind, ErrorKind::Conflict);
    assert_eq!(taken.action, Some(dogr_shell::ActionRequired::NameTaken));

    // A host goes by its name or its id; the call carries the id.
    live.machine_rm("studio", quick()).unwrap();
    live.machine_rm("host:a", quick()).unwrap();
    assert_eq!(
        sent(&fake, "hosts.remove"),
        [json!({"id": "host:a"}), json!({"id": "host:a"})]
    );
    // `removed: false` is a host that is no longer there.
    let gone = live.machine_rm("unset", quick()).unwrap_err();
    assert_eq!(gone.kind, ErrorKind::NotFound);
    // The server itself, and a host nobody listed, never reach `hosts.remove`.
    let before = sent(&fake, "hosts.remove").len();
    assert_eq!(
        live.machine_rm("host-1", quick()).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        live.machine_rm("nobody", quick()).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(sent(&fake, "hosts.remove").len(), before);
    // `connect` is not a Rex command.
    assert_eq!(
        live.machine_connect("studio", quick()).unwrap_err().kind,
        ErrorKind::Unsupported
    );
}

/// A request with a field of herdr-core, no name, a name that is too long or no address is refused before the wire.
// TEST:commands_rex[a_host_request_with_a_field_of_herdr_core_is_refused]
#[test]
fn a_host_request_with_a_field_of_herdr_core_is_refused() {
    let (fake, _blocks, live) = start();
    let good = || MachineAdd {
        name: Some("lab".into()),
        endpoints: vec!["lab.example.test".into()],
        ..MachineAdd::default()
    };
    for (add, why) in [
        (
            MachineAdd {
                target: Some("me@lab".into()),
                ..good()
            },
            "an ssh destination",
        ),
        (
            MachineAdd {
                via: Some("provider".into()),
                ..good()
            },
            "a command",
        ),
        (
            MachineAdd {
                session: Some("s".into()),
                ..good()
            },
            "a session",
        ),
        (
            MachineAdd {
                temporary: true,
                ..good()
            },
            "a temporary host",
        ),
        (
            MachineAdd {
                name: None,
                ..good()
            },
            "no name",
        ),
        (
            MachineAdd {
                name: Some("n".repeat(65)),
                ..good()
            },
            "a name of 65 characters",
        ),
        (
            MachineAdd {
                endpoints: Vec::new(),
                ..good()
            },
            "no address",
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
    assert!(sent(&fake, "hosts.put").is_empty(), "nothing was sent");
    // 64 characters is the limit and still goes through.
    live.machine_add(
        &MachineAdd {
            name: Some("n".repeat(64)),
            ..good()
        },
        quick(),
    )
    .unwrap();
    assert_eq!(sent(&fake, "hosts.put").len(), 1);
}

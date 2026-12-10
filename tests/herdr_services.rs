//! The services of a herdr-core connection against a fake core (design section 9.1).
//!
//! The fake core checks the exact parameters of every call and answers with canned results. Nothing here starts a
//! real herdr-core, and every name, id and address is made up.
#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::{connect, connect_with};
use dogr_shell::herdr::Connection;
use dogr_shell::{
    ActionRequired, AddMachine, CallOptions, ConnectionId, DisplayFacts, Documents, EXEC_MAX_INPUT,
    EditFile, ErrorKind, ExecProgram, ExecRequest, FileAccess, FileTransfer, LimitKind, Limits,
    LinkState, MachineAdmin, MachineExec, MachineId, Origin, PaneId, ReadFile, RouteKind,
    RunOptions, ScopedMachineId, Size, TerminalAdmin, TextEdit, WriteFile,
};
use serde_json::json;

/// The connection id of every test.
fn connection_id() -> ConnectionId {
    ConnectionId::new("c1")
}

/// The machine the fake core runs on (its hello says `core-1`).
fn host() -> ScopedMachineId {
    ScopedMachineId::new(connection_id(), MachineId::new("core-1"))
}

/// An added machine with the made-up persistent id `box-id`.
fn boxed() -> ScopedMachineId {
    ScopedMachineId::new(connection_id(), MachineId::new("box-id"))
}

/// Calls that fail fast when the fake core stays silent.
fn quick() -> CallOptions {
    CallOptions::with_timeout(Duration::from_secs(5))
}

/// Ends a test: closes the connection and waits for the fake core's script.
///
/// * `conn` - the connection.
/// * `core` - the thread of the fake core.
fn finish(conn: Connection, core: std::thread::JoinHandle<()>) {
    conn.close();
    core.join().unwrap();
}

/// A document is read and written with its version; the host needs no `on`, another machine is named by id.
// TEST:herdr_services[a_document_is_read_and_written_with_its_version]
#[test]
fn a_document_is_read_and_written_with_its_version() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(method, "doc.get");
        assert_eq!(params, json!({"name": "notes"}));
        core.reply(id, json!({"value": {"a": 1}, "version": 3}));
        let (id, method, params) = core.request();
        assert_eq!(method, "doc.get");
        assert_eq!(params, json!({"name": "notes", "on": "box-id"}));
        core.reply(id, json!({"value": null, "version": 0}));
        let (id, method, params) = core.request();
        assert_eq!(method, "doc.set");
        assert_eq!(
            params,
            json!({"name": "notes", "value": {"a": 2}, "version": 3})
        );
        core.reply(id, json!({"version": 4}));
        let (id, method, params) = core.request();
        assert_eq!(method, "doc.set");
        assert_eq!(params["on"], "box-id");
        core.reply(id, json!({"version": 1}));
        core.drain();
    });
    let read = conn.get(&host(), "notes", quick()).unwrap();
    assert!(read.exists());
    assert_eq!((read.version, read.value), (3, json!({"a": 1})));
    // A document never written reads as version 0 and null, and says it does not exist.
    let never = conn.get(&boxed(), "notes", quick()).unwrap();
    assert_eq!(never.version, 0);
    assert!(!never.exists());
    let written = conn
        .compare_set(&host(), "notes", 3, &json!({"a": 2}), quick())
        .unwrap();
    assert_eq!((written.version, written.value), (4, json!({"a": 2})));
    let first = conn
        .compare_set(&boxed(), "notes", 0, &json!({}), quick())
        .unwrap();
    assert_eq!(first.version, 1);
    finish(conn, core);
}

/// A write against a version that is no longer current is a conflict, and a lost answer is an unknown outcome.
// TEST:herdr_services[a_stale_document_write_is_a_conflict]
#[test]
fn a_stale_document_write_is_a_conflict() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "version is old", "data": {"kind": "conflict"}}),
        );
        // The second write is read and then the core goes away without answering.
        let _ = core.request();
    });
    let error = conn
        .compare_set(&host(), "notes", 1, &json!({}), quick())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Conflict);
    assert_eq!(error.backend_kind.as_deref(), Some("conflict"));
    let error = conn
        .compare_set(&host(), "notes", 1, &json!({}), quick())
        .unwrap_err();
    assert_eq!(
        error.kind,
        ErrorKind::OutcomeUnknown,
        "a write whose answer was lost may have happened"
    );
    finish(conn, core);
}

/// The list puts the machine the core runs on first, then the added ones, with no terminals.
// TEST:herdr_services[machines_are_listed_host_first]
#[test]
fn machines_are_listed_host_first() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!((method.as_str(), params), ("machine.list", json!({})));
        core.reply(
            id,
            json!({"machines": [
                {"name": "box", "id": "box-id", "target": "me@box", "state": "connected",
                 "host": "box.example", "version": "1.2.3"},
                {"name": "far", "id": "far-id", "target": "ssh far", "via": true, "state": "unreachable",
                 "why": "no route"},
            ]}),
        );
        core.drain();
    });
    let machines = conn.list(&connection_id(), quick()).unwrap();
    let names: Vec<_> = machines.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["fake", "box", "far"]);
    assert_eq!(machines[0].origin, Origin::Host);
    assert_eq!(machines[1].id, boxed());
    assert_eq!(machines[1].host.as_deref(), Some("box.example"));
    assert_eq!(machines[1].version.as_deref(), Some("1.2.3"));
    assert_eq!(machines[1].link, LinkState::Connected);
    assert_eq!(machines[1].route.as_ref().unwrap().kind, RouteKind::Ssh);
    assert_eq!(machines[2].link, LinkState::Unreachable);
    assert_eq!(machines[2].link_detail.as_deref(), Some("no route"));
    assert_eq!(machines[2].route.as_ref().unwrap().kind, RouteKind::Command);
    assert!(
        machines
            .iter()
            .all(|m| m.workspaces.is_empty() && m.unplaced.is_empty())
    );
    finish(conn, core);
}

/// An added machine comes back with its id, and a refusal keeps what the person can do about it.
// TEST:herdr_services[adding_a_machine_returns_it]
#[test]
fn adding_a_machine_returns_it() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(method, "machine.add");
        assert_eq!(
            params,
            json!({"target": "me@box", "name": "box", "session": "work", "temporary": true})
        );
        core.reply(
            id,
            json!({"name": "box", "id": "box-id", "target": "me@box", "host": "box.example",
                   "version": "1.2.3", "temporary": true}),
        );
        let (id, method, params) = core.request();
        assert_eq!(method, "machine.add");
        assert_eq!(params, json!({"via": "ssh -J jump far"}));
        core.reply(
            id,
            json!({"name": "far", "id": "far-id", "via": true, "target": "ssh -J jump far"}),
        );
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "needs a password", "data": {"kind": "login_needed"}}),
        );
        let (id, _, _) = core.request();
        core.reply(id, json!({"id": "no-name"}));
        core.drain();
    });
    let added = conn
        .add(
            &connection_id(),
            &AddMachine {
                target: Some("me@box".into()),
                name: Some("box".into()),
                session: Some("work".into()),
                temporary: true,
                ..AddMachine::default()
            },
            quick(),
        )
        .unwrap();
    assert_eq!(added.id, boxed());
    assert_eq!(added.origin, Origin::Proxied);
    assert_eq!(added.host.as_deref(), Some("box.example"));
    assert!(added.temporary);
    assert_eq!(
        added.link,
        LinkState::Connected,
        "a record without a state has just talked"
    );
    let via = conn
        .add(
            &connection_id(),
            &AddMachine {
                via: Some("ssh -J jump far".into()),
                ..AddMachine::default()
            },
            quick(),
        )
        .unwrap();
    assert_eq!(via.route.as_ref().unwrap().kind, RouteKind::Command);
    let refused = conn
        .add(
            &connection_id(),
            &AddMachine {
                target: Some("me@locked".into()),
                ..AddMachine::default()
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(refused.action, Some(ActionRequired::LoginNeeded));
    let nameless = conn
        .add(
            &connection_id(),
            &AddMachine {
                target: Some("me@odd".into()),
                ..AddMachine::default()
            },
            quick(),
        )
        .unwrap_err();
    assert_eq!(nameless.kind, ErrorKind::Protocol);
    finish(conn, core);
}

/// A request needs exactly one way to reach the machine, and nothing is sent when it has none or two.
// TEST:herdr_services[a_request_needs_exactly_one_way_to_reach]
#[test]
fn a_request_needs_exactly_one_way_to_reach() {
    let (conn, core) = connect(|core| {
        core.handshake();
        // Nothing may arrive: the script ends when the connection does.
        assert!(core.next_frame().is_none(), "no request was expected");
    });
    for request in [
        AddMachine::default(),
        AddMachine {
            target: Some("me@box".into()),
            via: Some("ssh box".into()),
            ..AddMachine::default()
        },
    ] {
        let error = conn.add(&connection_id(), &request, quick()).unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput));
    }
    finish(conn, core);
}

/// A machine is removed and connected by its id; the core takes the name, so the list is read first.
// TEST:herdr_services[a_machine_is_removed_and_connected_by_its_id]
#[test]
fn a_machine_is_removed_and_connected_by_its_id() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let list = json!({"machines": [
            {"name": "box", "id": "box-id", "target": "me@box", "state": "unreachable"}]});
        for method in ["machine.rm", "machine.connect"] {
            let (id, listed, _) = core.request();
            assert_eq!(listed, "machine.list");
            core.reply(id, list.clone());
            let (id, called, params) = core.request();
            assert_eq!(called, method);
            assert_eq!(params, json!({"machine": "box"}));
            core.reply(
                id,
                if method == "machine.rm" {
                    json!({})
                } else {
                    json!({"name": "box", "id": "box-id", "target": "me@box", "state": "connected"})
                },
            );
        }
        // An id the core does not list is not found, without a call that could remove the wrong machine.
        let (id, listed, _) = core.request();
        assert_eq!(listed, "machine.list");
        core.reply(id, list);
        core.drain();
    });
    conn.remove(&boxed(), quick()).unwrap();
    let back = conn.connect(&boxed(), quick()).unwrap();
    assert_eq!(back.link, LinkState::Connected);
    let ghost = ScopedMachineId::new(connection_id(), MachineId::new("gone-id"));
    assert_eq!(
        conn.remove(&ghost, quick()).unwrap_err().kind,
        ErrorKind::NotFound
    );
    // The machine the core runs on is not an added machine: refused before any call.
    assert_eq!(
        conn.remove(&host(), quick()).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        conn.connect(&host(), quick()).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    finish(conn, core);
}

/// A machine is renamed by its id: the core is asked by the name it has now, the answer keeps the id under the new
/// name, a refused name keeps its kind, and an empty name or the core's own machine never reaches the core.
// TEST:herdr_services[a_machine_is_renamed_by_its_id]
#[test]
fn a_machine_is_renamed_by_its_id() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let list = json!({"machines": [
            {"name": "box", "id": "box-id", "target": "me@box", "state": "connected"}]});
        // First a good rename, then one the core refuses because another machine has the name.
        for taken in [false, true] {
            let (id, listed, _) = core.request();
            assert_eq!(listed, "machine.list");
            core.reply(id, list.clone());
            let (id, called, params) = core.request();
            assert_eq!(called, "machine.rename");
            if taken {
                assert_eq!(params, json!({"machine": "box", "new_name": "other"}));
                core.reply_error(
                    id,
                    json!({"code": -32000, "message": "name taken", "data": {"kind": "name_taken"}}),
                );
            } else {
                assert_eq!(params, json!({"machine": "box", "new_name": "shelf"}));
                core.reply(
                    id,
                    json!({"name": "shelf", "id": "box-id", "target": "me@box", "state": "connected"}),
                );
            }
        }
        core.drain();
    });
    let renamed = conn.rename(&boxed(), "shelf", quick()).unwrap();
    assert_eq!(renamed.id, boxed());
    assert_eq!(renamed.name, "shelf");
    let taken = conn.rename(&boxed(), "other", quick()).unwrap_err();
    assert_eq!(taken.kind, ErrorKind::Conflict);
    assert_eq!(taken.action, Some(ActionRequired::NameTaken));
    // Refused before any call: an empty name and the machine the core runs on.
    assert_eq!(
        conn.rename(&boxed(), "   ", quick()).unwrap_err().action,
        Some(ActionRequired::InvalidInput)
    );
    assert_eq!(
        conn.rename(&host(), "x", quick()).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    finish(conn, core);
}

/// A program is run on the machine named and its output comes back as bytes with the way it ended.
// TEST:herdr_services[a_program_is_run_and_its_output_is_read]
#[test]
fn a_program_is_run_and_its_output_is_read() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(method, "machine.exec");
        assert_eq!(
            params,
            json!({"argv": ["git", "status"], "timeout": 5.0, "on": "box-id", "cwd": "/work"})
        );
        // "ok\n" and "oops" in base64.
        core.reply(
            id,
            json!({"code": 0, "stdout": "b2sK", "stderr": "b29wcw==", "truncated": false,
                   "timed_out": false, "ms": 42}),
        );
        let (id, _, params) = core.request();
        assert_eq!(params, json!({"argv": ["true"], "timeout": 1.5}));
        core.reply(
            id,
            json!({"signal": 9, "stdout": "", "stderr": "", "truncated": true, "timed_out": true, "ms": 1500}),
        );
        let (id, _, _) = core.request();
        core.reply(id, json!({"code": 0, "stdout": "!!", "stderr": ""}));
        core.drain();
    });
    let argv = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    let reply = conn
        .exec(
            &boxed(),
            &argv(&["git", "status"]),
            Some("/work"),
            Duration::from_secs(5),
            quick(),
        )
        .unwrap();
    assert!(reply.success());
    assert_eq!(reply.stdout_text(), "ok\n");
    assert_eq!(reply.stderr_text(), "oops");
    assert_eq!(reply.elapsed, Duration::from_millis(42));
    let killed = conn
        .exec(
            &host(),
            &argv(&["true"]),
            None,
            Duration::from_millis(1500),
            quick(),
        )
        .unwrap();
    assert!(!killed.success());
    assert_eq!((killed.code, killed.signal), (None, Some(9)));
    assert!(killed.truncated && killed.timed_out);
    // Output that is not base64 is a broken answer, not an empty one.
    let broken = conn
        .exec(
            &host(),
            &argv(&["true"]),
            None,
            Duration::from_secs(1),
            quick(),
        )
        .unwrap_err();
    assert_eq!(broken.kind, ErrorKind::Protocol);
    // No program: refused before any call.
    let empty = conn
        .exec(&host(), &[], None, Duration::from_secs(1), quick())
        .unwrap_err();
    assert_eq!(empty.action, Some(ActionRequired::InvalidInput));
    finish(conn, core);
}

/// A request with a shell line, a directory, variables and input is sent in the core's own words: `line` instead of
/// `argv`, the input as base64, and only the keys that were set. A request the library can see is wrong is refused
/// before any call.
// TEST:herdr_services[a_program_is_run_with_input_and_environment]
#[test]
fn a_program_is_run_with_input_and_environment() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(method, "machine.exec");
        // "hi\n" in base64; the line form has no `argv`, and the variables go as an object.
        assert_eq!(
            params,
            json!({"line": "cat | wc -c", "timeout": 60.0, "on": "box-id", "cwd": "/work",
                   "env": {"A": "1", "B": ""}, "input": "aGkK"})
        );
        core.reply(
            id,
            json!({"code": 3, "stdout": "", "stderr": "", "truncated": false, "timed_out": false, "ms": 7}),
        );
        // Without variables and input the call is as plain as before: no `env` and no `input` keys.
        let (id, _, params) = core.request();
        assert_eq!(params, json!({"argv": ["true"], "timeout": 60.0}));
        core.reply(
            id,
            json!({"code": 0, "stdout": "", "stderr": "", "truncated": false, "timed_out": false, "ms": 1}),
        );
        core.drain();
    });
    let mut request = ExecRequest::new(ExecProgram::Line("cat | wc -c".into()));
    request.cwd = Some("/work".into());
    request.env = BTreeMap::from([("A".into(), "1".into()), ("B".into(), String::new())]);
    request.input = b"hi\n".to_vec();
    let failed = conn.exec_with(&boxed(), &request, quick()).unwrap();
    // A program that ends with a code is a result, not an error.
    assert_eq!((failed.code, failed.success()), (Some(3), false));
    let plain = ExecRequest::new(ExecProgram::Argv(vec!["true".into()]));
    assert!(conn.exec_with(&host(), &plain, quick()).unwrap().success());

    // Refused before any call, each with the action that says the request is the caller's to change.
    let with = |change: &dyn Fn(&mut ExecRequest)| {
        let mut bad = ExecRequest::new(ExecProgram::Argv(vec!["true".into()]));
        change(&mut bad);
        conn.exec_with(&host(), &bad, quick()).unwrap_err()
    };
    let refusals = [
        with(&|r| r.program = ExecProgram::Argv(Vec::new())),
        with(&|r| r.program = ExecProgram::Argv(vec![String::new()])),
        with(&|r| r.program = ExecProgram::Line("  ".into())),
        with(&|r| r.cwd = Some(String::new())),
        with(&|r| r.env = BTreeMap::from([(String::new(), "x".into())])),
        with(&|r| r.env = BTreeMap::from([("A=B".into(), "x".into())])),
        with(&|r| r.input = vec![0; EXEC_MAX_INPUT + 1]),
        with(&|r| r.timeout = Duration::ZERO),
    ];
    for error in &refusals {
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{error}");
    }
    // Exactly the limit is allowed.
    let mut limit = ExecRequest::new(ExecProgram::Argv(vec!["true".into()]));
    limit.input = vec![0; EXEC_MAX_INPUT];
    assert!(limit.check().is_ok());
    finish(conn, core);
}

/// A terminal is started with every option in the core's own words, and its address becomes a pane id.
// TEST:herdr_services[a_terminal_is_started_on_a_machine]
#[test]
fn a_terminal_is_started_on_a_machine() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.run");
        assert_eq!(
            params,
            json!({"argv": ["pi"], "cwd": "/w", "env": {"TERM": "xterm"},
                   "labels": {"a": "2"}, "size": {"cols": 100, "rows": 30},
                   "display": {"fg": "#ffffff", "cell": [8, 16]}, "keep": true, "on": "box-id"})
        );
        core.reply(id, json!({"address": "box/t7"}));
        // The machine's own shell on the host: every key is left out.
        let (id, _, params) = core.request();
        assert_eq!(params, json!({}));
        core.reply(id, json!({"address": "t1"}));
        let (id, _, _) = core.request();
        core.reply(id, json!({"state": "live"}));
        core.drain();
    });
    let options = RunOptions {
        target: boxed(),
        argv: vec!["pi".into()],
        cwd: Some("/w".into()),
        env: BTreeMap::from([("TERM".to_owned(), "xterm".to_owned())]),
        // A later pair with the same key wins.
        labels: vec![("a".into(), "1".into()), ("a".into(), "2".into())],
        size: Some(Size {
            cols: 100,
            rows: 30,
        }),
        display: Some(DisplayFacts {
            fg: Some([255, 255, 255]),
            cell_px: Some((8, 16)),
            ..DisplayFacts::default()
        }),
        keep: true,
    };
    let pane = conn.run(&options, quick()).unwrap();
    assert_eq!(pane, PaneId::new(boxed(), "box/t7"));
    let shell = conn.run(&RunOptions::shell(host()), quick()).unwrap();
    assert_eq!(shell, PaneId::new(host(), "t1"));
    let error = conn.run(&RunOptions::shell(host()), quick()).unwrap_err();
    assert_eq!(
        error.kind,
        ErrorKind::Protocol,
        "a reply without an address is broken"
    );
    finish(conn, core);
}

/// A terminal is killed and labelled by its native id; an empty value removes a label, an empty list is refused.
// TEST:herdr_services[a_terminal_is_killed_and_labelled]
#[test]
fn a_terminal_is_killed_and_labelled() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.label");
        assert_eq!(
            params,
            json!({"terminal": "box/t7", "labels": {"a": "1", "b": ""}})
        );
        core.reply(id, json!({}));
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.kill");
        assert_eq!(params, json!({"terminal": "box/t7"}));
        core.reply(id, json!({}));
        core.drain();
    });
    let pane = PaneId::new(boxed(), "box/t7");
    let labels = [
        ("a".to_owned(), "1".to_owned()),
        ("b".to_owned(), String::new()),
    ];
    conn.set_labels(&pane, &labels, quick()).unwrap();
    let none = conn.set_labels(&pane, &[], quick()).unwrap_err();
    assert_eq!(none.action, Some(ActionRequired::InvalidInput));
    conn.kill(&pane, quick()).unwrap();
    finish(conn, core);
}

/// A file is sent as base64 beside a terminal and the path the core made comes back.
// TEST:herdr_services[a_file_is_put_beside_a_terminal]
#[test]
fn a_file_is_put_beside_a_terminal() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.put");
        assert_eq!(
            params,
            json!({"terminal": "box/t7", "name": "shot.png", "data": "AAECA/r7"})
        );
        core.reply(id, json!({"path": "/tmp/dogr/shot.png", "bytes": 6}));
        let (id, _, _) = core.request();
        core.reply(id, json!({"bytes": 0}));
        core.drain();
    });
    let pane = PaneId::new(boxed(), "box/t7");
    let path = conn
        .put_file(&pane, "shot.png", &[0, 1, 2, 3, 250, 251], quick())
        .unwrap();
    assert_eq!(path, "/tmp/dogr/shot.png");
    // An empty file is allowed; a reply without the path is broken.
    let broken = conn.put_file(&pane, "empty", &[], quick()).unwrap_err();
    assert_eq!(broken.kind, ErrorKind::Protocol);
    // A name with a folder in it, or no name, is refused before any call.
    for name in ["", "a/b.png", "/etc/passwd"] {
        let error = conn.put_file(&pane, name, &[1], quick()).unwrap_err();
        assert_eq!(
            error.action,
            Some(ActionRequired::InvalidInput),
            "name {name:?}"
        );
    }
    finish(conn, core);
}

/// A text file is read by lines on the core's machine and on another one, and what the core cannot read is classified.
// TEST:herdr_services[a_text_file_is_read_by_lines]
#[test]
fn a_text_file_is_read_by_lines() {
    let (conn, core) = connect(|core| {
        let mut hello = common::std_hello();
        hello["methods"]
            .as_array_mut()
            .unwrap()
            .push(json!("file.read"));
        core.handshake_with(hello);
        let (id, method, params) = core.request();
        assert_eq!(method, "file.read");
        assert_eq!(
            params,
            json!({"path": "log.txt", "cwd": "/srv", "offset": 2, "limit": 2})
        );
        core.reply(
            id,
            json!({"text": "b\nc\n", "first": 2, "last": 3, "lines": 9}),
        );
        let (id, method, params) = core.request();
        assert_eq!(method, "file.read");
        assert_eq!(params, json!({"path": "/x", "on": "box-id"}));
        // An empty file has no lines: the last one is before the first.
        core.reply(id, json!({"text": "", "first": 1, "last": 0, "lines": 0}));
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "not_text", "data": {"kind": "not_text"}}),
        );
        let (id, _, _) = core.request();
        // A reply without `lines` is broken, not zero lines.
        core.reply(id, json!({"text": "x", "first": 1, "last": 1}));
        core.drain();
    });
    let request = |path: &str, cwd: Option<&str>, offset, limit| ReadFile {
        path: path.into(),
        cwd: cwd.map(str::to_owned),
        offset,
        limit,
    };
    let read = conn
        .read_text(
            &host(),
            &request("log.txt", Some("/srv"), Some(2), Some(2)),
            quick(),
        )
        .unwrap();
    assert_eq!(
        (read.text.as_str(), read.first, read.last, read.lines),
        ("b\nc\n", 2, 3, 9)
    );
    // A file on an added machine goes with `on`; an empty one comes back with last < first.
    let empty = conn
        .read_text(&boxed(), &request("/x", None, None, None), quick())
        .unwrap();
    assert_eq!(
        (empty.text.as_str(), empty.first, empty.last, empty.lines),
        ("", 1, 0, 0)
    );
    // A file that is not text is a request to change, not a failure of the core.
    let binary = conn
        .read_text(&host(), &request("/bin/ls", None, None, None), quick())
        .unwrap_err();
    assert_eq!(binary.kind, ErrorKind::Protocol);
    assert_eq!(binary.action, Some(ActionRequired::InvalidInput));
    let broken = conn
        .read_text(&host(), &request("/y", None, None, None), quick())
        .unwrap_err();
    assert_eq!(broken.kind, ErrorKind::Protocol);
    finish(conn, core);
}

/// A text file is edited by exact text on the core's machine and on another one: the call carries the replacements as
/// they were typed, the answer is the path and the new size, and a text that is not found once is a conflict.
// TEST:herdr_services[a_text_file_is_edited_by_exact_text]
#[test]
fn a_text_file_is_edited_by_exact_text() {
    let (conn, core) = connect(|core| {
        let mut hello = common::std_hello();
        hello["methods"]
            .as_array_mut()
            .unwrap()
            .push(json!("file.edit"));
        core.handshake_with(hello);
        let (id, method, params) = core.request();
        assert_eq!(method, "file.edit");
        // Two replacements keep their order; a deletion is an empty `new`; the core's own machine has no `on`.
        assert_eq!(
            params,
            json!({"path": "notes.txt", "cwd": "/srv",
                   "edits": [{"old": "a", "new": "b"}, {"old": "gone\n", "new": ""}]})
        );
        core.reply(id, json!({"path": "/srv/notes.txt", "bytes": 12}));
        let (id, method, params) = core.request();
        assert_eq!(method, "file.edit");
        assert_eq!(
            params,
            json!({"path": "/x", "edits": [{"old": "1", "new": "2"}], "on": "box-id"})
        );
        core.reply(id, json!({"path": "/x", "bytes": 0}));
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "the old text is in the file 2 times",
                   "data": {"kind": "edit_failed"}}),
        );
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "not text", "data": {"kind": "not_text"}}),
        );
        let (id, _, _) = core.request();
        // A reply without the size is broken.
        core.reply(id, json!({"path": "/z"}));
        core.drain();
    });
    let edit = |path: &str, cwd: Option<&str>, pairs: &[(&str, &str)]| EditFile {
        path: path.into(),
        cwd: cwd.map(str::to_owned),
        edits: pairs
            .iter()
            .map(|(old, new)| TextEdit {
                old: (*old).into(),
                new: (*new).into(),
            })
            .collect(),
    };
    let saved = conn
        .edit_text(
            &host(),
            &edit("notes.txt", Some("/srv"), &[("a", "b"), ("gone\n", "")]),
            quick(),
        )
        .unwrap();
    assert_eq!((saved.path.as_str(), saved.bytes), ("/srv/notes.txt", 12));
    // A file on an added machine goes with `on`; an empty result is a size of 0, not a missing one.
    let empty = conn
        .edit_text(&boxed(), &edit("/x", None, &[("1", "2")]), quick())
        .unwrap();
    assert_eq!((empty.path.as_str(), empty.bytes), ("/x", 0));
    // A text that is found twice is a conflict that keeps the core's words, and the file is as it was.
    let twice = conn
        .edit_text(&host(), &edit("/y", None, &[("a", "b")]), quick())
        .unwrap_err();
    assert_eq!(twice.kind, ErrorKind::Conflict);
    assert_eq!(twice.backend_kind.as_deref(), Some("edit_failed"));
    assert!(twice.message.contains("2 times"));
    // A file that is not text is a request to change.
    let binary = conn
        .edit_text(&host(), &edit("/bin/ls", None, &[("a", "b")]), quick())
        .unwrap_err();
    assert_eq!(binary.action, Some(ActionRequired::InvalidInput));
    let broken = conn
        .edit_text(&host(), &edit("/z", None, &[("a", "b")]), quick())
        .unwrap_err();
    assert_eq!(broken.kind, ErrorKind::Protocol);
    finish(conn, core);
}

/// What cannot be an edit is refused before anything is sent: no path, no replacement, an empty old text (the number
/// says which one), and replacements over the connection's limit.
// TEST:herdr_services[a_file_edit_that_cannot_work_is_refused_before_sending]
#[test]
fn a_file_edit_that_cannot_work_is_refused_before_sending() {
    let limits = Limits {
        upload_bytes: 8,
        ..Limits::default()
    };
    let (conn, core) = connect_with(limits, |core| {
        let mut hello = common::std_hello();
        hello["methods"]
            .as_array_mut()
            .unwrap()
            .push(json!("file.edit"));
        core.handshake_with(hello);
        assert!(core.next_frame().is_none(), "no request was expected");
    });
    let pair = |old: &str, new: &str| TextEdit {
        old: old.into(),
        new: new.into(),
    };
    let request = |path: &str, edits: Vec<TextEdit>| EditFile {
        path: path.into(),
        cwd: None,
        edits,
    };
    for (what, request) in [
        ("no path", request("", vec![pair("a", "b")])),
        ("no replacement", request("/x", vec![])),
        (
            "an empty old text",
            request("/x", vec![pair("a", "b"), pair("", "c")]),
        ),
    ] {
        let error = conn.edit_text(&host(), &request, quick()).unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{what}");
    }
    let empty_second = conn
        .edit_text(
            &host(),
            &request("/x", vec![pair("a", "b"), pair("", "c")]),
            quick(),
        )
        .unwrap_err();
    assert!(empty_second.message.contains("replacement 2"));
    // Nine bytes of text over a limit of eight.
    let big = conn
        .edit_text(
            &host(),
            &request("/x", vec![pair("aaaa", "bbbbb")]),
            quick(),
        )
        .unwrap_err();
    assert_eq!(big.kind, ErrorKind::LimitExceeded);
    assert!(
        big.message
            .contains(&format!("{:?}", LimitKind::UploadBytes))
    );
    finish(conn, core);
}

/// A file is written where there is none: the core is asked first (one line of the path), and only a "no such file"
/// lets the write go on. A write that may replace asks nothing. The bytes travel as base64 and the answer is the path
/// and the size.
// TEST:herdr_services[a_file_is_written_when_it_is_not_there]
#[test]
fn a_file_is_written_when_it_is_not_there() {
    let (conn, core) = connect(|core| {
        let mut hello = common::std_hello();
        for method in ["file.read", "file.write"] {
            hello["methods"].as_array_mut().unwrap().push(json!(method));
        }
        core.handshake_with(hello);
        // The first write asks whether the file is there: one line of it, with the same path and start.
        let (id, method, params) = core.request();
        assert_eq!(method, "file.read");
        assert_eq!(
            params,
            json!({"path": "out.bin", "cwd": "/srv", "limit": 1})
        );
        core.reply_error(
            id,
            json!({"code": -32000, "message": "no file /srv/out.bin", "data": {"kind": "not_found"}}),
        );
        let (id, method, params) = core.request();
        assert_eq!(method, "file.write");
        // The bytes 1, 2, 3 as base64; the core's own machine has no `on`.
        assert_eq!(
            params,
            json!({"path": "out.bin", "data": "AQID", "cwd": "/srv"})
        );
        core.reply(id, json!({"path": "/srv/out.bin", "bytes": 3}));
        // A write that may replace asks nothing, goes to the machine it names, and may be empty.
        let (id, method, params) = core.request();
        assert_eq!(method, "file.write");
        assert_eq!(params, json!({"path": "/x", "data": "", "on": "box-id"}));
        core.reply(id, json!({"path": "/x", "bytes": 0}));
        // A reply without the size is broken.
        let (id, _, _) = core.request();
        core.reply(id, json!({"path": "/z"}));
        core.drain();
    });
    let request = |path: &str, cwd: Option<&str>, replace| WriteFile {
        path: path.into(),
        cwd: cwd.map(str::to_owned),
        replace,
    };
    let saved = conn
        .write_file(
            &host(),
            &request("out.bin", Some("/srv"), false),
            &[1, 2, 3],
            quick(),
        )
        .unwrap();
    assert_eq!((saved.path.as_str(), saved.bytes), ("/srv/out.bin", 3));
    let empty = conn
        .write_file(&boxed(), &request("/x", None, true), &[], quick())
        .unwrap();
    assert_eq!((empty.path.as_str(), empty.bytes), ("/x", 0));
    let broken = conn
        .write_file(&host(), &request("/z", None, true), b"a", quick())
        .unwrap_err();
    assert_eq!(broken.kind, ErrorKind::Protocol);
    finish(conn, core);
}

/// Something at the path is not replaced unless the request allows it: a file that is read, an empty one, a file that
/// is not text and a folder all count as "there" and nothing is written; a failure that says nothing about the path
/// is passed on and nothing is written either.
// TEST:herdr_services[a_file_that_is_there_is_not_replaced_unless_allowed]
#[test]
fn a_file_that_is_there_is_not_replaced_unless_allowed() {
    let (conn, core) = connect(|core| {
        let mut hello = common::std_hello();
        for method in ["file.read", "file.write"] {
            hello["methods"].as_array_mut().unwrap().push(json!(method));
        }
        core.handshake_with(hello);
        // A file with a line, and an empty one.
        let (id, method, _) = core.request();
        assert_eq!(method, "file.read");
        core.reply(
            id,
            json!({"text": "x\n", "first": 1, "last": 1, "lines": 3}),
        );
        let (id, _, _) = core.request();
        core.reply(id, json!({"text": "", "first": 1, "last": 0, "lines": 0}));
        // Not text; a folder (the core says "not a regular file" as invalid parameters).
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "not text", "data": {"kind": "not_text"}}),
        );
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32602, "message": "/srv is not a regular file", "data": {"kind": "invalid_params"}}),
        );
        // Failures that say nothing about the path.
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "/etc/x: permission denied", "data": {"kind": "io"}}),
        );
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "no machine", "data": {"kind": "machine_unknown"}}),
        );
        // The question may be asked again when its reply is lost, so it is not marked as a change; the write after
        // it is. A last request shows that none of the above wrote anything: this one is a write of its own.
        let (id, method, _) = core.request();
        assert_eq!(method, "file.read");
        core.reply_error(
            id,
            json!({"code": -32000, "message": "gone", "data": {"kind": "not_found"}}),
        );
        let (id, method, _) = core.request();
        assert_eq!(method, "file.write");
        core.reply(id, json!({"path": "/p", "bytes": 1}));
        core.drain();
    });
    let request = WriteFile {
        path: "/p".into(),
        ..WriteFile::default()
    };
    let write = || conn.write_file(&host(), &request, b"a", quick());
    for what in [
        "a file",
        "an empty file",
        "a file that is not text",
        "a folder",
    ] {
        let error = write().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Conflict, "{what}");
        assert_eq!(error.action, Some(ActionRequired::FileExists), "{what}");
        assert!(error.message.contains("nothing was written"), "{what}");
    }
    let denied = write().unwrap_err();
    assert_eq!(denied.kind, ErrorKind::Protocol);
    assert_eq!(denied.backend_kind.as_deref(), Some("io"));
    assert_eq!(denied.action, None);
    assert_eq!(write().unwrap_err().kind, ErrorKind::NotFound);
    assert_eq!(write().unwrap().bytes, 1);
    finish(conn, core);
}

/// What cannot be a write is refused before anything is sent: no path, content over the connection's limit, and (for
/// a write that asks first) a core that cannot read files.
// TEST:herdr_services[a_file_write_that_cannot_work_is_refused_before_sending]
#[test]
fn a_file_write_that_cannot_work_is_refused_before_sending() {
    let limits = Limits {
        upload_bytes: 4,
        ..Limits::default()
    };
    let (conn, core) = connect_with(limits, |core| {
        let mut hello = common::std_hello();
        // Only the write: a core that cannot read a file cannot be asked "is it there?".
        hello["methods"]
            .as_array_mut()
            .unwrap()
            .push(json!("file.write"));
        core.handshake_with(hello);
        assert!(core.next_frame().is_none(), "no request was expected");
    });
    let request = |path: &str, replace| WriteFile {
        path: path.into(),
        cwd: None,
        replace,
    };
    let no_path = conn
        .write_file(&host(), &request("", true), b"a", quick())
        .unwrap_err();
    assert_eq!(no_path.action, Some(ActionRequired::InvalidInput));
    // Five bytes over a limit of four, with or without the question.
    for replace in [true, false] {
        let big = conn
            .write_file(&host(), &request("/x", replace), &[0; 5], quick())
            .unwrap_err();
        assert_eq!(big.kind, ErrorKind::LimitExceeded, "{replace}");
        assert!(
            big.message
                .contains(&format!("{:?}", LimitKind::UploadBytes))
        );
    }
    // The question needs `file.read`; the core has none, so nothing is written on a guess.
    let blind = conn
        .write_file(&host(), &request("/x", false), b"a", quick())
        .unwrap_err();
    assert_eq!(blind.kind, ErrorKind::Unsupported);
    assert!(blind.message.contains("file.read"));
    finish(conn, core);
}

/// A file over the connection's limit is refused before anything is sent.
// TEST:herdr_services[a_file_over_the_limit_is_refused_before_sending]
#[test]
fn a_file_over_the_limit_is_refused_before_sending() {
    let limits = Limits {
        upload_bytes: 4,
        ..Limits::default()
    };
    let (conn, core) = connect_with(limits, |core| {
        core.handshake();
        assert!(core.next_frame().is_none(), "no request was expected");
    });
    let pane = PaneId::new(boxed(), "box/t7");
    let error = conn.put_file(&pane, "big", &[0; 5], quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::LimitExceeded);
    assert!(
        error
            .message
            .contains(&format!("{:?}", LimitKind::UploadBytes))
    );
    finish(conn, core);
}

/// A core that lacks a method answers `Unsupported` before any call.
// TEST:herdr_services[a_core_without_the_method_is_unsupported]
#[test]
fn a_core_without_the_method_is_unsupported() {
    let (conn, core) = connect(|core| {
        let mut hello = common::std_hello();
        hello["methods"] = json!(["hello"]);
        core.handshake_with(hello);
        assert!(core.next_frame().is_none(), "no request was expected");
    });
    let pane = PaneId::new(boxed(), "t");
    let unsupported = |kind: ErrorKind| assert_eq!(kind, ErrorKind::Unsupported);
    unsupported(conn.get(&host(), "n", quick()).unwrap_err().kind);
    unsupported(
        conn.compare_set(&host(), "n", 0, &json!({}), quick())
            .unwrap_err()
            .kind,
    );
    unsupported(
        conn.read_text(
            &host(),
            &ReadFile {
                path: "x".into(),
                cwd: None,
                offset: None,
                limit: None,
            },
            quick(),
        )
        .unwrap_err()
        .kind,
    );
    unsupported(
        conn.edit_text(
            &host(),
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
        .unwrap_err()
        .kind,
    );
    unsupported(
        conn.write_file(
            &host(),
            &WriteFile {
                path: "/x".into(),
                replace: true,
                ..WriteFile::default()
            },
            b"a",
            quick(),
        )
        .unwrap_err()
        .kind,
    );
    unsupported(conn.list(&connection_id(), quick()).unwrap_err().kind);
    unsupported(
        conn.add(
            &connection_id(),
            &AddMachine {
                target: Some("x".into()),
                ..AddMachine::default()
            },
            quick(),
        )
        .unwrap_err()
        .kind,
    );
    unsupported(conn.remove(&boxed(), quick()).unwrap_err().kind);
    unsupported(conn.connect(&boxed(), quick()).unwrap_err().kind);
    unsupported(
        conn.exec(
            &host(),
            &["x".to_owned()],
            None,
            Duration::from_secs(1),
            quick(),
        )
        .unwrap_err()
        .kind,
    );
    unsupported(
        conn.run(&RunOptions::shell(host()), quick())
            .unwrap_err()
            .kind,
    );
    unsupported(conn.kill(&pane, quick()).unwrap_err().kind);
    unsupported(
        conn.set_labels(&pane, &[("a".into(), "b".into())], quick())
            .unwrap_err()
            .kind,
    );
    unsupported(conn.put_file(&pane, "f", &[1], quick()).unwrap_err().kind);
    finish(conn, core);
}

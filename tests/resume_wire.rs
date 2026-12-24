//! Named arguments of a terminal's resume command against a fake backend (design D60).
//!
//! The fake backend checks the exact call and answers with canned results shaped like the ones the backend's own schema
//! documents. Nothing here starts a real backend, and every name, path and id is made up.
#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dogr_shell::commands::{Command, CommandName, Reply, Terminals};
use dogr_shell::herdr::frame::kind;
use dogr_shell::herdr::{Connection, HerdrLive};
use dogr_shell::live::{Route, Terminal};
use dogr_shell::{
    BackendKind, CallOptions, Capability, ConnectionId, ErrorKind, MachineId, PaneId, ResumeArgs,
    ScopedMachineId,
};
use serde_json::{Value, json};

/// The machine of the made-up core.
fn host() -> ScopedMachineId {
    ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new("core-1"))
}

/// The pane every test asks about: terminal `t7` of the made-up core.
fn pane() -> PaneId {
    PaneId::new(host(), "t7")
}

/// Calls that fail fast when the fake backend stays silent.
fn quick() -> CallOptions {
    CallOptions::with_timeout(Duration::from_secs(5))
}

/// Opens a connection to a fake dogr-backend that offers the call and then runs `script`.
///
/// * `script` - what the fake backend does once the handshake is done.
fn backend(
    script: impl FnOnce(&mut common::FakeCore) + Send + 'static,
) -> (Connection, std::thread::JoinHandle<()>) {
    common::connect_as(BackendKind::DogrBackend, move |core| {
        core.handshake_with(common::dogr_resume_hello());
        script(core);
        core.drain();
    })
}

/// Ends a test: closes the connection and waits for the fake backend's script.
///
/// * `conn` - the connection.
/// * `core` - the thread of the fake backend.
fn finish(conn: Connection, core: std::thread::JoinHandle<()>) {
    conn.close();
    core.join().unwrap();
}

/// The terminal and the names are sent as the backend takes them, and the program, its folder and the values found are
/// read. The same call works through the `Terminals` trait, which is how a viewer that holds the backend as a trait
/// object reaches it.
// TEST:resume_wire[the_named_arguments_of_a_terminal_are_read]
#[test]
fn the_named_arguments_of_a_terminal_are_read() {
    let (conn, core) = backend(|core| {
        for _ in 0..2 {
            let (id, method, params) = core.request();
            assert_eq!(method, "terminal.resume_args");
            assert_eq!(
                params,
                json!({"terminal": "t7", "names": ["--session", "--session-dir"]})
            );
            core.reply(
                id,
                json!({"resume": {
                    "program": "agent", "cwd": "/work/app", "values": {"--session": "made-up-id"},
                    "added_later": true,
                }}),
            );
        }
    });
    assert!(conn.info().supports(Capability::ResumeArgs));
    let names = ["--session", "--session-dir"];
    let expected = ResumeArgs {
        program: "agent".to_owned(),
        cwd: Some("/work/app".to_owned()),
        values: BTreeMap::from([("--session".to_owned(), "made-up-id".to_owned())]),
    };
    assert_eq!(
        conn.resume_args(&pane(), &names, quick()).unwrap(),
        Some(expected.clone())
    );

    // The same through the trait, on the object a viewer holds.
    let live = HerdrLive::with_host(conn, ConnectionId::new("c1"), host(), Route::UNIX_SOCKET);
    let handle: &dyn Terminals = &live;
    let terminal = Terminal::Herdr(pane());
    assert_eq!(
        handle.resume_args(&terminal, &names, quick()).unwrap(),
        Some(expected)
    );
    drop(live);
    core.join().unwrap();
}

/// No resume command is an answer, not an error; a terminal that is gone is an error.
// TEST:resume_wire[a_terminal_without_a_resume_command_says_nothing]
#[test]
fn a_terminal_without_a_resume_command_says_nothing() {
    let (conn, core) = backend(|core| {
        let (id, _, _) = core.request();
        core.reply(id, json!({"resume": null}));
        // The folder may be unknown and no name may match.
        let (id, _, _) = core.request();
        core.reply(
            id,
            json!({"resume": {"program": "agent", "cwd": null, "values": {}}}),
        );
    });
    assert_eq!(
        conn.resume_args(&pane(), &["--session"], quick()).unwrap(),
        None
    );
    let bare = conn
        .resume_args(&pane(), &["--session"], quick())
        .unwrap()
        .expect("a command");
    assert_eq!((bare.cwd, bare.values.len()), (None, 0));
    finish(conn, core);
}

/// A backend that does not list the method is not asked: herdr-core, and a dogr-backend before 0.1.23-d5.
// TEST:resume_wire[a_core_without_the_method_is_not_asked]
#[test]
fn a_core_without_the_method_is_not_asked() {
    for (what, hello) in [
        ("herdr-core", common::std_hello()),
        ("an older dogr-backend", common::dogr_hello()),
    ] {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = calls.clone();
        let (conn, core) = common::connect_as(BackendKind::DogrBackend, move |core| {
            core.handshake_with(hello);
            while let Some(frame) = core.next_frame() {
                if (frame.channel, frame.kind) == (0, kind::DATA) {
                    let message: Value = serde_json::from_slice(&frame.payload).unwrap();
                    seen.lock().unwrap().push(message["method"].to_string());
                }
            }
        });
        let live = HerdrLive::with_host(conn, ConnectionId::new("c1"), host(), Route::UNIX_SOCKET);
        let handle: &dyn Terminals = &live;
        assert!(!handle.info().supports(Capability::ResumeArgs), "{what}");
        let terminal = Terminal::Herdr(pane());
        let error = handle
            .resume_args(&terminal, &["--session"], quick())
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{what}");
        drop(live);
        core.join().unwrap();
        assert!(calls.lock().unwrap().is_empty(), "{what}: {calls:?}");
    }
}

/// An answer that does not fit is a protocol error that never quotes the answer (a session id or a folder of the person
/// can be in it).
// TEST:resume_wire[an_answer_that_does_not_fit_is_a_protocol_error_without_its_text]
#[test]
fn an_answer_that_does_not_fit_is_a_protocol_error_without_its_text() {
    let (conn, core) = backend(|core| {
        for reply in [
            json!({"resume": {"program": "agent", "values": "PRIVATE-TEXT"}}),
            json!({"other": "PRIVATE-TEXT"}),
            json!("PRIVATE-TEXT"),
        ] {
            let (id, _, _) = core.request();
            core.reply(id, reply);
        }
    });
    for _ in 0..3 {
        let error = conn
            .resume_args(&pane(), &["--session"], quick())
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol);
        assert!(!error.message.contains("PRIVATE-TEXT"), "{}", error.message);
        assert!(
            error.message.contains("terminal.resume_args"),
            "{}",
            error.message
        );
    }
    finish(conn, core);
}

/// The command form answers the same as the call, a backend that has the method is said to support it, and the answer
/// keeps its shape through the envelope's JSON, also when there is no command.
// TEST:resume_wire[the_command_form_reads_the_same_answer]
#[test]
fn the_command_form_reads_the_same_answer() {
    let (conn, core) = backend(|core| {
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.resume_args");
        assert_eq!(params, json!({"terminal": "t7", "names": ["--session"]}));
        core.reply(id, json!({"resume": null}));
    });
    let live = HerdrLive::with_host(conn, ConnectionId::new("c1"), host(), Route::UNIX_SOCKET);
    assert!(live.supports(CommandName::ResumeArgs));
    let reply = live
        .execute(
            &Command::ResumeArgs {
                terminal: Terminal::Herdr(pane()),
                names: vec!["--session".into()],
            },
            quick(),
        )
        .unwrap();
    assert_eq!(reply, Reply::ResumeArgs { resume: None });
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        json!({"command": "resume_args", "result": {"resume": null}})
    );
    live.connection().close();
    core.join().unwrap();
}

//! The calls both backends share ([`Live`]) against a fake herdr-core and a fake Rex server: what a start sends,
//! what it refuses, and that a terminal of the other backend is never touched.
//!
//! Nothing here starts a real backend, and every name, id and address is made up.
#![cfg(all(unix, feature = "herdr", feature = "rex"))]

mod common;
mod rexcommon;

use std::time::Duration;

use common::connect;
use dogr_shell::herdr::HerdrLive;
use dogr_shell::live::{Live, Route, StartOptions, StartSupport, Terminal};
use dogr_shell::rex::RexLive;
use dogr_shell::{
    AttachOptions, BackendKind, CallOptions, ConnectionId, ErrorKind, MachineId, PaneId,
    ScopedMachineId, Size,
};
use rexcommon::{Answer, open_with};
use serde_json::json;

/// The connection id of every test.
fn connection_id() -> ConnectionId {
    ConnectionId::new("c1")
}

/// The machine the fake core runs on.
fn host() -> ScopedMachineId {
    ScopedMachineId::new(connection_id(), MachineId::new("core-1"))
}

/// An added machine with a made-up id.
fn boxed() -> ScopedMachineId {
    ScopedMachineId::new(connection_id(), MachineId::new("box-id"))
}

/// Calls that fail fast when the fake stays silent.
fn quick() -> CallOptions {
    CallOptions::with_timeout(Duration::from_secs(5))
}

/// A size for attach calls that must not reach the wire.
const GRID: Size = Size {
    cols: 100,
    rows: 30,
};

/// A herdr-core start sends every option in the core's words (the host when no machine is named), a stop kills the
/// pane, and a Rex terminal is refused without a call.
// TEST:live_start[a_terminal_started_by_a_live_connection_is_attached_and_stopped]
#[test]
fn a_herdr_terminal_is_started_and_stopped_through_live() {
    let (conn, core) = connect(|core| {
        core.handshake();
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.run");
        assert_eq!(
            params,
            json!({"argv": ["pi"], "cwd": "/w", "labels": {"a": "1"},
                   "env": {"TERM": "xterm-256color"},
                   "size": {"cols": 100, "rows": 30}, "keep": true})
        );
        core.reply(id, json!({"address": "t1"}));
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.run");
        assert_eq!(params, json!({"on": "box-id"}));
        core.reply(id, json!({"address": "box/t7"}));
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.kill");
        assert_eq!(params, json!({"terminal": "t1"}));
        core.reply(id, json!({}));
        core.drain();
    });
    let live = HerdrLive::with_host(conn, connection_id(), host(), Route::UNIX_SOCKET);
    assert_eq!(live.kind(), BackendKind::Herdr);
    assert_eq!(live.route(), Route::UNIX_SOCKET);

    let mut options = StartOptions::new();
    options.argv = vec!["pi".into()];
    options.cwd = Some("/w".into());
    options.labels = vec![("a".into(), "1".into())];
    options.env.insert("TERM".into(), "xterm-256color".into());
    options.size = Some(GRID);
    options.keep = true;
    let first = live.start(&options, quick()).unwrap();
    assert_eq!(first, Terminal::Herdr(PaneId::new(host(), "t1")));

    let mut elsewhere = StartOptions::new();
    elsewhere.machine = Some(boxed());
    let second = live.start(&elsewhere, quick()).unwrap();
    assert_eq!(second, Terminal::Herdr(PaneId::new(boxed(), "box/t7")));

    live.stop(&first, quick()).unwrap();

    // A terminal of the other backend is refused before anything is sent.
    let rex = Terminal::Rex {
        session: "s".into(),
        block: "b".into(),
    };
    let attach = live.attach(&rex, GRID, &AttachOptions::default(), quick());
    assert_eq!(attach.err().map(|e| e.kind), Some(ErrorKind::Unsupported));
    assert_eq!(
        live.stop(&rex, quick()).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    live.close();
    core.join().unwrap();
}

/// What a caller hands to [`HerdrLive::with_cleanup`] (an `ssh` forward) runs when the connection is closed, and
/// the connection stays usable for its own close: the cleanup runs after it, once for every close.
// TEST:live_start[a_cleanup_runs_when_the_connection_is_closed]
#[test]
fn a_cleanup_runs_when_the_connection_is_closed() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    let (conn, core) = connect(|core| {
        core.handshake();
        core.drain();
    });
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let live = HerdrLive::with_host(conn, connection_id(), host(), Route::SSH_FORWARD)
        .with_cleanup(Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
    assert_eq!(live.route(), Route::SSH_FORWARD);
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "nothing runs before a close"
    );
    live.close();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    // A second close is allowed: the cleanup is called again and must cope with that.
    live.close();
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    core.join().unwrap();
}

/// A Rex start makes a session that holds one shell and keeps the ids of both; a stop destroys the session, and a
/// herdr-core terminal is refused without a call.
// TEST:live_start[a_terminal_started_by_a_live_connection_is_attached_and_stopped]
#[test]
fn a_rex_terminal_is_started_and_stopped_through_live() {
    let (conn, fake) = open_with(
        |method, payload| match method {
            "session.create" => Answer::Ok(json!({
                "session_id": "session-1",
                "initial_windows": [{"block_ids": ["block-1"]}]
            })),
            "session.destroy" => {
                assert_eq!(payload, &json!({"session_id": "session-1"}));
                Answer::Ok(json!({}))
            }
            _ => Answer::Ok(json!({})),
        },
        dogr_shell::Limits::default(),
    );
    let live = RexLive::new(conn, connection_id());
    assert_eq!(live.kind(), BackendKind::Rex);
    assert_eq!(live.route(), Route::UNIX_SOCKET);

    // The size is a hint a Rex terminal does not use, and the server's own machine may be named.
    let mut options = StartOptions::new();
    options.size = Some(GRID);
    options.machine = Some(ScopedMachineId::new(
        connection_id(),
        MachineId::new("host-1"),
    ));
    let terminal = live.start(&options, quick()).unwrap();
    assert_eq!(
        terminal,
        Terminal::Rex {
            session: "session-1".into(),
            block: "block-1".into()
        }
    );
    live.stop(&terminal, quick()).unwrap();

    let herdr = Terminal::Herdr(PaneId::new(host(), "t1"));
    let attach = live.attach(&herdr, GRID, &AttachOptions::default(), quick());
    assert_eq!(attach.err().map(|e| e.kind), Some(ErrorKind::Unsupported));
    assert_eq!(
        live.stop(&herdr, quick()).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    live.close();
    let methods = fake.methods();
    assert_eq!(
        methods
            .iter()
            .filter(|m| m.starts_with("session."))
            .collect::<Vec<_>>(),
        ["session.create", "session.destroy"]
    );
}

/// Closing one block sends `block.close` with the session and the block, and never `session.destroy`.
// TEST:live_start[a_rex_block_is_closed_without_ending_its_session]
#[test]
fn a_rex_block_is_closed_without_ending_its_session() {
    let (conn, fake) = open_with(
        |method, payload| {
            if method == "block.close" {
                assert_eq!(
                    payload,
                    &json!({"session_id": "session-1", "block_id": "block-2"})
                );
            }
            Answer::Ok(json!({}))
        },
        dogr_shell::Limits::default(),
    );
    let live = RexLive::new(conn, connection_id());
    live.close_block("session-1", "block-2", quick()).unwrap();
    live.close();
    let methods = fake.methods();
    assert!(methods.iter().any(|m| m == "block.close"));
    assert!(methods.iter().all(|m| m != "session.destroy"));
}

/// A field Rex cannot apply, or a machine of another connection, fails the start before any call.
// TEST:live_start[a_start_with_a_field_the_backend_cannot_honor_is_refused]
#[test]
fn a_start_with_a_field_rex_cannot_honor_is_refused() {
    let (conn, fake) = open_with(|_, _| Answer::Ok(json!({})), dogr_shell::Limits::default());
    let live = RexLive::new(conn, connection_id());
    let refuse = |change: &dyn Fn(&mut StartOptions)| {
        let mut options = StartOptions::new();
        change(&mut options);
        live.start(&options, quick()).unwrap_err().kind
    };
    assert_eq!(
        refuse(&|o| o.argv = vec!["pi".into()]),
        ErrorKind::Unsupported
    );
    assert_eq!(
        refuse(&|o| o.cwd = Some("/w".into())),
        ErrorKind::Unsupported
    );
    assert_eq!(
        refuse(&|o| o.labels = vec![("a".into(), "1".into())]),
        ErrorKind::Unsupported
    );
    assert_eq!(refuse(&|o| o.keep = true), ErrorKind::Unsupported);
    assert_eq!(
        refuse(&|o| {
            o.env.insert("TERM".into(), "xterm-256color".into());
        }),
        ErrorKind::Unsupported
    );
    assert_eq!(
        refuse(&|o| {
            o.machine = Some(ScopedMachineId::new(
                ConnectionId::new("other"),
                MachineId::new("host-1"),
            ))
        }),
        ErrorKind::Unsupported
    );
    live.close();
    assert!(
        fake.methods().iter().all(|m| !m.starts_with("session.")),
        "a refused start sends nothing"
    );
}

/// A backend says which start fields it applies without a call, and the answer matches what its start refuses: the
/// fields herdr-core takes are all listed, and Rex lists none and refuses each one.
// TEST:live_start[a_backend_says_which_start_fields_it_applies]
#[test]
fn a_backend_says_which_start_fields_it_applies() {
    let (conn, fake) = open_with(|_, _| Answer::Ok(json!({})), dogr_shell::Limits::default());
    let rex = RexLive::new(conn, connection_id());
    assert_eq!(rex.start_support(), StartSupport::NONE);
    rex.close();
    drop(fake);
    let (conn, core) = connect(|core| {
        core.handshake();
        core.drain();
    });
    let herdr = HerdrLive::with_host(conn, connection_id(), host(), Route::UNIX_SOCKET);
    assert_eq!(herdr.start_support(), StartSupport::ALL);
    herdr.close();
    core.join().unwrap();
}

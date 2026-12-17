//! The report of the folder questions of a dogr-backend against a fake backend (design D59).
//!
//! The fake backend checks the exact call and answers with canned status results shaped like the ones the backend's
//! own schema documents. Nothing here starts a real backend, and every name, path and time is made up.
#![cfg(unix)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dogr_shell::commands::Terminals;
use dogr_shell::herdr::frame::kind;
use dogr_shell::herdr::{Connection, HerdrLive};
use dogr_shell::live::Route;
use dogr_shell::{
    BackendKind, CallOptions, Capability, ConnectionId, ErrorKind, FolderAccess, FolderQuestion,
    MachineId, ProtectedFolder, ScopedMachineId,
};
use serde_json::{Value, json};

/// Calls that fail fast when the fake backend stays silent.
fn quick() -> CallOptions {
    CallOptions::with_timeout(Duration::from_secs(5))
}

/// The methods the fake backend was asked for, in order.
type Calls = Arc<Mutex<Vec<String>>>;

/// Opens a connection to a fake dogr-backend that answers `hello` as given and then runs `script`.
///
/// * `hello` - the hello result the fake backend sends.
/// * `script` - what the fake backend does once the handshake is done; it may use `core.request()` to read a call.
fn backend(
    hello: Value,
    script: impl FnOnce(&mut common::FakeCore) + Send + 'static,
) -> (Connection, std::thread::JoinHandle<()>) {
    common::connect_as(BackendKind::DogrBackend, move |core| {
        core.handshake_with(hello);
        script(core);
        core.drain();
    })
}

/// Opens a connection to a fake dogr-backend that only writes down which methods it is asked for.
///
/// * `hello` - the hello result the fake backend sends.
fn listening(hello: Value) -> (Connection, std::thread::JoinHandle<()>, Calls) {
    let calls: Calls = Arc::default();
    let seen = calls.clone();
    let (conn, core) = common::connect_as(BackendKind::DogrBackend, move |core| {
        core.handshake_with(hello);
        while let Some(frame) = core.next_frame() {
            if (frame.channel, frame.kind) == (0, kind::DATA) {
                let message: Value = serde_json::from_slice(&frame.payload).unwrap();
                seen.lock()
                    .unwrap()
                    .push(message["method"].as_str().unwrap().to_owned());
            }
        }
    });
    (conn, core, calls)
}

/// Ends a test: closes the connection and waits for the fake backend's script.
///
/// * `conn` - the connection.
/// * `core` - the thread of the fake backend.
fn finish(conn: Connection, core: std::thread::JoinHandle<()>) {
    conn.close();
    core.join().unwrap();
}

/// A `server.status` result around a `folder_access` field, with the other fields the backend always sends.
///
/// * `folder_access` - the field's value; `None` leaves the field out, as a backend that watches nothing does.
fn status(folder_access: Option<Value>) -> Value {
    let mut status = json!({
        "core": {"id": "core-1", "name": "fake"}, "version": "0.1.23-d1", "pid": 4242, "uptime_ms": 1000,
        "holder": null, "holders": [], "live": 0, "finished": 0, "installed_by": null,
        "keeps_running_after_logout": null, "logout_linger_user": null,
    });
    if let Some(folder_access) = folder_access {
        status["folder_access"] = folder_access;
    }
    status
}

/// A report with one question about Documents and one about a folder this library does not know.
fn asking() -> Value {
    json!({
        "full_disk_access": false,
        "asking": [
            {"folder": "documents", "since_ms": 1_797_494_670_924u64},
            {"folder": "photos", "since_ms": 1_797_494_671_000u64},
        ],
        "app": "/Users/someone/.local/share/dogr-backend/Dogr Backend.app",
    })
}

/// A backend that announces the report is asked with `server.status` and nothing else, and its answer is read: the
/// questions in the order they came, Full Disk Access, and the app to add. The same call works through the
/// `Terminals` trait, which is how a program that holds the backend as a trait object reaches it.
// TEST:access_wire[a_core_that_reports_the_questions_is_asked_and_the_answer_is_read]
#[test]
fn a_core_that_reports_the_questions_is_asked_and_the_answer_is_read() {
    let (conn, core) = backend(common::dogr_mac_hello(), |core| {
        for _ in 0..2 {
            let (id, method, params) = core.request();
            assert_eq!(method, "server.status");
            assert_eq!(params, json!({}));
            core.reply(id, status(Some(asking())));
        }
    });
    assert!(conn.info().supports(Capability::FolderAccess));
    let report = conn
        .folder_access(quick())
        .unwrap()
        .expect("the backend reports");
    assert_eq!(report.full_disk_access, Some(false));
    assert_eq!(
        report.asking,
        vec![
            FolderQuestion {
                folder: ProtectedFolder::Documents,
                since_ms: 1_797_494_670_924,
            },
            FolderQuestion {
                folder: ProtectedFolder::Other,
                since_ms: 1_797_494_671_000,
            },
        ]
    );
    assert!(report.is_asking());
    assert_eq!(
        report.app,
        "/Users/someone/.local/share/dogr-backend/Dogr Backend.app"
    );

    // The same through the trait, on the object a program holds.
    let id = ConnectionId::new("c1");
    let host = ScopedMachineId::new(id.clone(), MachineId::new("core-1"));
    let live = HerdrLive::with_host(conn, id, host, Route::UNIX_SOCKET);
    let handle: &dyn Terminals = &live;
    assert!(handle.info().supports(Capability::FolderAccess));
    assert_eq!(handle.folder_access(quick()).unwrap(), Some(report));
    drop(live);
    core.join().unwrap();
}

/// A report is written as the backend writes it and read back the same: an unknown folder reads as `Other` and a
/// field the backend adds later is ignored; a missing list is an empty one.
// TEST:access_wire[a_report_is_read_with_its_questions_and_an_unknown_folder_is_other]
#[test]
fn a_report_is_read_with_its_questions_and_an_unknown_folder_is_other() {
    let mut report = asking();
    report["added_later"] = json!({"anything": true});
    let read: FolderAccess = serde_json::from_value(report).unwrap();
    assert_eq!(read.asking[0].folder, ProtectedFolder::Documents);
    assert_eq!(read.asking[1].folder, ProtectedFolder::Other);

    for (name, folder) in [
        ("desktop", ProtectedFolder::Desktop),
        ("documents", ProtectedFolder::Documents),
        ("downloads", ProtectedFolder::Downloads),
        ("network_volumes", ProtectedFolder::NetworkVolumes),
        ("removable_volumes", ProtectedFolder::RemovableVolumes),
    ] {
        let question: FolderQuestion =
            serde_json::from_value(json!({"folder": name, "since_ms": 5})).unwrap();
        assert_eq!(question.folder, folder, "{name}");
        // The name goes out as it came in, so a report can be kept in a file.
        assert_eq!(serde_json::to_value(question).unwrap()["folder"], name);
    }

    // "Not known" and "nothing asked" are what the backend says for a first look: both fields may be left out.
    let quiet: FolderAccess =
        serde_json::from_value(json!({"full_disk_access": null, "app": "/x/Dogr Backend.app"}))
            .unwrap();
    assert_eq!(quiet.full_disk_access, None);
    assert!(!quiet.is_asking());
    let granted: FolderAccess = serde_json::from_value(
        json!({"full_disk_access": true, "asking": [], "app": "/x/Dogr Backend.app"}),
    )
    .unwrap();
    assert_eq!(granted.full_disk_access, Some(true));
    assert_eq!(
        serde_json::from_value::<FolderAccess>(serde_json::to_value(&read).unwrap()).unwrap(),
        read
    );
}

/// A status with no `folder_access` (or a null one) is "nothing to report", not an error: the backend leaves the field
/// out when it stops watching.
// TEST:access_wire[a_status_without_the_report_says_nothing]
#[test]
fn a_status_without_the_report_says_nothing() {
    let (conn, core) = backend(common::dogr_mac_hello(), |core| {
        let (id, _, _) = core.request();
        core.reply(id, status(None));
        let (id, _, _) = core.request();
        core.reply(id, status(Some(Value::Null)));
    });
    assert_eq!(conn.folder_access(quick()).unwrap(), None);
    assert_eq!(conn.folder_access(quick()).unwrap(), None);
    finish(conn, core);
}

/// A backend that does not announce the report is not asked: the capability needs the method and the feature
/// together, and without it the call answers `Unsupported` before anything is sent.
// TEST:access_wire[a_core_that_does_not_announce_the_report_is_not_asked]
#[test]
fn a_core_that_does_not_announce_the_report_is_not_asked() {
    // A dogr-backend that does not run from its app (or is not on a Mac): the method, but not the feature.
    let mut no_feature = common::dogr_mac_hello();
    no_feature["features"]
        .as_array_mut()
        .unwrap()
        .retain(|f| f != "folder_access");
    // The feature without the method claims nothing either.
    let mut no_method = common::dogr_mac_hello();
    no_method["methods"]
        .as_array_mut()
        .unwrap()
        .retain(|m| m != "server.status");
    for (what, hello) in [
        ("a plain dogr-backend", common::dogr_hello()),
        ("no feature", no_feature),
        ("no method", no_method),
    ] {
        let (conn, core, calls) = listening(hello);
        assert!(!conn.info().supports(Capability::FolderAccess), "{what}");
        let error = conn.folder_access(quick()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{what}");
        finish(conn, core);
        assert!(calls.lock().unwrap().is_empty(), "{what}: {calls:?}");
    }

    // herdr-core itself, through the trait: the same answer, nothing sent.
    let calls: Calls = Arc::default();
    let seen = calls.clone();
    let (conn, core) = common::connect(move |core| {
        core.handshake();
        while let Some(frame) = core.next_frame() {
            if (frame.channel, frame.kind) == (0, kind::DATA) {
                seen.lock().unwrap().push(String::from("a call"));
            }
        }
    });
    let id = ConnectionId::new("c1");
    let host = ScopedMachineId::new(id.clone(), MachineId::new("core-1"));
    let live = HerdrLive::with_host(conn, id, host, Route::UNIX_SOCKET);
    let handle: &dyn Terminals = &live;
    assert!(!handle.info().supports(Capability::FolderAccess));
    let error = handle.folder_access(quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    drop(live);
    core.join().unwrap();
    assert!(calls.lock().unwrap().is_empty());
}

/// An answer that does not fit is a protocol error that never quotes the answer (the app path of a person's computer
/// is in it); only a missing field is named.
// TEST:access_wire[an_answer_that_does_not_fit_is_a_protocol_error_without_its_text]
#[test]
fn an_answer_that_does_not_fit_is_a_protocol_error_without_its_text() {
    let (conn, core) = backend(common::dogr_mac_hello(), |core| {
        // A value of the wrong kind: serde's own complaint would quote it.
        let (id, _, _) = core.request();
        core.reply(
            id,
            status(Some(json!({
                "full_disk_access": "SECRET-ANSWER-TEXT", "asking": [], "app": "/Users/someone/x",
            }))),
        );
        // A field that is missing is named, since that says nothing about the person.
        let (id, _, _) = core.request();
        core.reply(
            id,
            status(Some(json!({"full_disk_access": null, "asking": []}))),
        );
        // A status that is not an object at all.
        let (id, _, _) = core.request();
        core.reply(id, json!("SECRET-STATUS-TEXT"));
    });
    let error = conn.folder_access(quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert!(
        !error.message.contains("SECRET-ANSWER-TEXT"),
        "{}",
        error.message
    );
    assert!(error.message.contains("server.status"), "{}", error.message);

    let error = conn.folder_access(quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert!(error.message.contains("app"), "{}", error.message);

    let error = conn.folder_access(quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert!(
        !error.message.contains("SECRET-STATUS-TEXT"),
        "{}",
        error.message
    );
    finish(conn, core);
}

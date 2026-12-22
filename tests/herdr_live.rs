//! Live checks of the herdr-core adapter against a real core.
//!
//! Every other test of this crate talks to a scripted fake core, which can be wrong about the details the library
//! depends on (the order of frames at attach, the replies of `resize`, the shape of a record). These tests start a
//! core of their own and are ignored by default. Run them with the `hc` program of the herdr-core installation:
//!
//! ```text
//! DOGR_SHELL_HC=$(command -v hc) cargo test --test herdr_live -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Isolation (design section 13): see `tests/common/isolated.rs`. A scratch session name, scratch `XDG_*`, `HOME` and
//! `ZDOTDIR` under `/tmp/dsl-<pid>`, an environment built from a clean map, and a check at the end that no process
//! of the scratch session is left. No test touches a running user session.
#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use common::isolated::IsolatedCore;
use dogr_shell::herdr::{Connection, ConnectionState, Watch, WatchConfig};
use dogr_shell::{
    AckMode, ActionRequired, AddMachine, AttachMode, AttachOptions, Attachment, CallOptions,
    DisplayFacts, Documents, EndReason, ErrorKind, FileTransfer, Input, LinkState, MachineAdmin,
    MachineExec, Origin, PaneId, ResizeOutcome, RunOptions, ScopedMachineId, Size, StreamItem,
    TerminalAdmin, World,
};
use serde_json::json;

/// How long a step may take before a test gives up.
const STEP: Duration = Duration::from_secs(20);

/// The scratch shell: zsh without the user's setup, or `sh` where there is no zsh.
fn shell_argv() -> Vec<String> {
    if std::path::Path::new("/bin/zsh").exists() {
        vec!["/bin/zsh".into(), "-f".into()]
    } else {
        vec!["/bin/sh".into(), "-i".into()]
    }
}

/// Starts the watch of a connection with the settings the desktop will use.
///
/// * `core` - the scratch core.
/// * `connection` - an open connection to it.
fn watch_of(core: &IsolatedCore, connection: &Connection) -> Watch {
    let mut config = WatchConfig::new(core.connection_id(), 1);
    config.unplaced_label = Some("dogr.float".to_owned());
    config.documents = vec!["live-workspaces".to_owned()];
    Watch::start(connection, config).expect("start the watch")
}

/// Waits until a world satisfies `done`.
///
/// * `watch` - the watch to read.
/// * `done` - the condition on the world.
/// * `what` - what is waited for, for the failure message.
fn world_until(watch: &Watch, done: impl Fn(&World) -> bool, what: &str) -> World {
    let end = Instant::now() + STEP;
    let mut seen = None;
    let mut last = watch.world();
    loop {
        if done(&last) {
            return last;
        }
        assert!(
            Instant::now() < end,
            "timed out waiting for {what}; last world: {}",
            serde_json::to_string(&last).unwrap()
        );
        if let Some(world) = watch.wait_newer(seen, Duration::from_millis(500)) {
            seen = Some((world.epoch, world.seq));
            last = world;
        }
    }
}

/// The scoped id of the machine the core runs on, from the first world.
///
/// * `world` - a world of the scratch core.
fn local_machine(world: &World) -> ScopedMachineId {
    let machine = world
        .machines
        .iter()
        .find(|m| m.origin == Origin::Host)
        .expect("the core's own machine is in the world");
    machine.id.clone()
}

/// Starts a shell on the local machine.
///
/// * `connection` - the connection.
/// * `machine` - the machine to run on.
/// * `size` - the size before the first viewer.
fn run_shell(connection: &Connection, machine: &ScopedMachineId, size: Size) -> PaneId {
    let mut options = RunOptions::shell(machine.clone());
    options.argv = shell_argv();
    options.size = Some(size);
    options.labels = vec![("dogr.live".to_owned(), "1".to_owned())];
    connection
        .run(&options, CallOptions::default())
        .expect("terminal.run")
}

/// What a test reads off an attachment: the output so far and how it ended.
struct Reader {
    /// The attachment being read.
    attachment: Attachment,
    /// All output bytes received so far.
    output: Vec<u8>,
    /// The end of the stream once it came.
    ended: Option<EndReason>,
}

impl Reader {
    /// Reads items until `done` is true of the output, acknowledging every output item as the desktop does after
    /// its parser has taken it.
    ///
    /// * `done` - the condition on the bytes received so far.
    /// * `what` - what is waited for, for the failure message.
    fn until(&mut self, done: impl Fn(&[u8]) -> bool, what: &str) {
        let end = Instant::now() + STEP;
        while !done(&self.output) {
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}; output so far: {:?}",
                String::from_utf8_lossy(&self.output)
            );
            match self.attachment.recv_timeout(Duration::from_millis(200)) {
                Ok(StreamItem::Output(bytes)) => {
                    self.attachment.handle().acknowledge(bytes.len());
                    self.output.extend_from_slice(&bytes);
                }
                Ok(StreamItem::Ended(reason)) => {
                    self.ended = Some(reason.clone());
                    panic!("the stream ended while waiting for {what}: {reason:?}");
                }
                Ok(_) | Err(_) => {}
            }
        }
    }
}

/// Whether `needle` occurs in `haystack`.
fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

/// The options the desktop attaches with: control mode, explicit acknowledgment, 2000 lines of history and 32 MiB of
/// extra credit.
fn desktop_options() -> AttachOptions {
    AttachOptions {
        mode: AttachMode::Control,
        history_lines: 2000,
        extra_credit: 32 << 20,
        ack: AckMode::Explicit,
        display: DisplayFacts {
            cell_px: Some((8, 18)),
            ..DisplayFacts::default()
        },
        // The desktop leaves the size to the client that has it.
        passive: true,
    }
}

/// The hello, `info()` and the first world of an empty core, and a started terminal that the watch then shows.
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn the_hello_the_info_and_the_first_world() {
    let core = IsolatedCore::start();
    let connection = core.connect();
    assert!(matches!(connection.state(), ConnectionState::Ready));
    let hello = connection.hello();
    assert_eq!(hello["framed"], json!(true), "hello: {hello}");
    for method in [
        "terminal.run",
        "terminal.attach",
        "terminal.kill",
        "terminal.label",
        "terminal.put",
        "doc.get",
        "doc.set",
        "machine.list",
        "machine.exec",
        "events.subscribe",
    ] {
        assert!(connection.has_method(method), "the core lists {method}");
    }
    let info = connection.info();
    eprintln!("info: {}", serde_json::to_string(&info).unwrap());

    // The first world is ready when `start` returns.
    let watch = watch_of(&core, &connection);
    let world = watch.world();
    let machine = world
        .machines
        .iter()
        .find(|m| m.origin == Origin::Host)
        .expect("the core's own machine");
    assert_eq!(machine.link, LinkState::Connected);
    assert!(
        world.panes().next().is_none(),
        "a fresh core has no terminals"
    );

    // A terminal started now shows up in the world, in the workspace the core made for it.
    let id = local_machine(&world);
    let pane = run_shell(&connection, &id, Size { cols: 80, rows: 24 });
    let world = world_until(
        &watch,
        |w| w.panes().any(|p| p.id == pane),
        "the new terminal in the world",
    );
    let seen = world.panes().find(|p| p.id == pane).unwrap();
    assert_eq!(seen.labels.get("dogr.live").map(String::as_str), Some("1"));
    assert!(
        world.machines.iter().any(|m| !m.workspaces.is_empty()),
        "the terminal sits in a workspace"
    );

    connection
        .kill(&pane, CallOptions::default())
        .expect("terminal.kill");
    world_until(
        &watch,
        |w| !w.panes().any(|p| p.id == pane),
        "the terminal gone from the world",
    );
    drop(watch);
    connection.close();
    assert!(core.shutdown().is_empty(), "nothing had to be killed");
}

/// A real shell: typed text reaches the program and its output the screen, a resize reaches the program, detaching
/// ends the attachment cleanly, and a terminal that is killed ends its stream.
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn a_terminal_is_run_typed_into_resized_detached_and_killed() {
    let core = IsolatedCore::start();
    let connection = core.connect();
    let watch = watch_of(&core, &connection);
    let machine = local_machine(&watch.world());
    let pane = run_shell(&connection, &machine, Size { cols: 80, rows: 24 });

    let attachment = connection
        .attach(
            &pane,
            Size { cols: 80, rows: 24 },
            &desktop_options(),
            CallOptions::default(),
        )
        .expect("terminal.attach");
    let mut reader = Reader {
        attachment,
        output: Vec::new(),
        ended: None,
    };
    let handle = reader.attachment.handle().clone();
    // The first paint is ordinary output: any bytes mean the shell is up.
    reader.until(|out| !out.is_empty(), "the first paint");

    // `$((6*7))` makes the typed line differ from its own output.
    handle
        .send(Input::Bytes(b"echo dogr-$((6*7))\r".to_vec()))
        .expect("type a command");
    reader.until(|out| contains(out, "dogr-42"), "the output `dogr-42`");

    // A paste with the bracketed hint: the program sees the text, and the markers are not shown by a plain shell.
    handle
        .send(Input::Paste {
            text: "echo pasted-$((2*3))".to_owned(),
            bracketed_hint: false,
        })
        .expect("paste");
    handle
        .send(Input::Bytes(b"\r".to_vec()))
        .expect("press return");
    reader.until(
        |out| contains(out, "pasted-6"),
        "the pasted command's output",
    );

    // A resize goes to the program; the answer is `Accepted` for the viewer that drives the size.
    assert_eq!(
        handle.resize(100, 30).expect("resize"),
        ResizeOutcome::Accepted
    );
    handle
        .send(Input::Bytes(b"stty size\r".to_vec()))
        .expect("type stty");
    reader.until(|out| contains(out, "30 100"), "`30 100` from stty size");
    let counters = handle.counters();
    assert_eq!(counters.inputs_rejected, 0, "{counters:?}");

    // The world sees the new size of the terminal.
    let world = world_until(
        &watch,
        |w| {
            w.panes().any(|p| {
                p.id == pane
                    && p.size
                        == Some(Size {
                            cols: 100,
                            rows: 30,
                        })
            })
        },
        "the new size in the world",
    );
    assert!(world.panes().any(|p| p.id == pane));

    // Detach: the stream ends with `Detached` and an input then says so.
    handle.detach();
    let end = Instant::now() + STEP;
    loop {
        assert!(Instant::now() < end, "no end after detach");
        if let Ok(StreamItem::Ended(reason)) =
            reader.attachment.recv_timeout(Duration::from_millis(200))
        {
            assert_eq!(reason, EndReason::Detached);
            break;
        }
    }
    assert!(handle.send(Input::Bytes(b"x".to_vec())).is_err());

    // Attach again, then kill the terminal: the stream ends because the terminal is gone.
    let again = connection
        .attach(
            &pane,
            Size {
                cols: 100,
                rows: 30,
            },
            &desktop_options(),
            CallOptions::default(),
        )
        .expect("attach again");
    let mut reader = Reader {
        attachment: again,
        output: Vec::new(),
        ended: None,
    };
    reader.until(|out| !out.is_empty(), "the repaint of the second attach");
    connection
        .kill(&pane, CallOptions::default())
        .expect("terminal.kill");
    let end = Instant::now() + STEP;
    let mut exited = false;
    loop {
        assert!(Instant::now() < end, "no end after kill (exited={exited})");
        match reader.attachment.recv_timeout(Duration::from_millis(200)) {
            Ok(StreamItem::Exited { .. }) => exited = true,
            Ok(StreamItem::Ended(reason)) => {
                eprintln!("the stream ended after kill: {reason:?}, exited item: {exited}");
                assert_eq!(reason, EndReason::Closed);
                break;
            }
            Ok(StreamItem::Output(bytes)) => reader.attachment.handle().acknowledge(bytes.len()),
            Ok(_) | Err(_) => {}
        }
    }
    drop(watch);
    connection.close();
    assert!(core.shutdown().is_empty(), "nothing had to be killed");
}

/// A document is written with `compare_set` and read back; a stale version is a conflict, and the watch carries the
/// document too.
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn a_document_is_written_and_read_with_compare_set() {
    let core = IsolatedCore::start();
    let connection = core.connect();
    let watch = watch_of(&core, &connection);
    let machine = local_machine(&watch.world());

    let missing = connection
        .get(&machine, "live-workspaces", CallOptions::default())
        .expect("read a document that does not exist");
    assert_eq!(missing.version, 0, "{missing:?}");
    assert!(missing.value.is_null());

    let first = connection
        .compare_set(
            &machine,
            "live-workspaces",
            0,
            &json!({"hello": "world"}),
            CallOptions::default(),
        )
        .expect("write version 1");
    assert_eq!(first.version, 1, "{first:?}");
    let read = connection
        .get(&machine, "live-workspaces", CallOptions::default())
        .expect("read it back");
    assert_eq!(read.version, 1);
    assert_eq!(read.value, json!({"hello": "world"}));

    // A writer that still holds version 0 lost the race.
    let stale = connection
        .compare_set(
            &machine,
            "live-workspaces",
            0,
            &json!({"hello": "again"}),
            CallOptions::default(),
        )
        .expect_err("a stale version is refused");
    assert_eq!(stale.kind, ErrorKind::Conflict, "{stale:?}");

    let second = connection
        .compare_set(
            &machine,
            "live-workspaces",
            1,
            &json!({"hello": "again"}),
            CallOptions::default(),
        )
        .expect("write version 2");
    assert_eq!(second.version, 2);

    // The watch reads the same document (a refresh, or the core's document event, brings it).
    watch.refresh();
    let end = Instant::now() + STEP;
    loop {
        let snapshot = watch.documents();
        if let Some(doc) = snapshot
            .get(&machine, "live-workspaces")
            .filter(|doc| doc.version == 2)
        {
            assert_eq!(doc.value, json!({"hello": "again"}));
            break;
        }
        assert!(Instant::now() < end, "the watch never showed version 2");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(watch);
    connection.close();
    assert!(core.shutdown().is_empty(), "nothing had to be killed");
}

/// The services the desktop uses besides the stream: a program run on the machine, labels set on a terminal and
/// a file put beside a terminal.
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn exec_labels_and_a_file_put_work_on_a_real_core() {
    let core = IsolatedCore::start();
    let connection = core.connect();
    let watch = watch_of(&core, &connection);
    let machine = local_machine(&watch.world());

    let reply = connection
        .exec(
            &machine,
            &[
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "echo out; echo err >&2; exit 3".to_owned(),
            ],
            None,
            Duration::from_secs(10),
            CallOptions::default(),
        )
        .expect("machine.exec");
    assert_eq!(reply.code, Some(3), "{reply:?}");
    assert_eq!(reply.stdout_text().trim(), "out");
    assert_eq!(reply.stderr_text().trim(), "err");
    assert!(!reply.truncated && !reply.timed_out);
    assert!(!reply.success());

    let slow = connection
        .exec(
            &machine,
            &["/bin/sh".to_owned(), "-c".to_owned(), "sleep 5".to_owned()],
            None,
            Duration::from_millis(300),
            CallOptions::default(),
        )
        .expect("a program that runs too long is a result");
    assert!(slow.timed_out, "{slow:?}");

    let pane = run_shell(&connection, &machine, Size { cols: 80, rows: 24 });
    connection
        .set_labels(
            &pane,
            &[("dogr.extra".to_owned(), "yes".to_owned())],
            CallOptions::default(),
        )
        .expect("terminal.label");
    let world = world_until(
        &watch,
        |w| {
            w.panes()
                .any(|p| p.id == pane && p.labels.contains_key("dogr.extra"))
        },
        "the label in the world",
    );
    let labels: BTreeMap<_, _> = world.panes().find(|p| p.id == pane).unwrap().labels.clone();
    assert_eq!(labels.get("dogr.extra").map(String::as_str), Some("yes"));
    connection
        .set_labels(
            &pane,
            &[("dogr.extra".to_owned(), String::new())],
            CallOptions::default(),
        )
        .expect("remove the label");
    world_until(
        &watch,
        |w| {
            w.panes()
                .any(|p| p.id == pane && !p.labels.contains_key("dogr.extra"))
        },
        "the label removed again",
    );

    let path = connection
        .put_file(&pane, "note.txt", b"dogr live\n", CallOptions::default())
        .expect("terminal.put");
    assert!(path.ends_with("note.txt"), "{path}");
    assert_eq!(
        std::fs::read(&path).expect("the file is there"),
        b"dogr live\n"
    );

    connection
        .kill(&pane, CallOptions::default())
        .expect("terminal.kill");
    // Once the world no longer lists the terminal, the core still keeps it as a finished one (`hc ls --all`), so a
    // second kill is answered normally; a terminal the core never knew is `NotFound`.
    world_until(
        &watch,
        |w| !w.panes().any(|p| p.id == pane),
        "the killed terminal gone from the world",
    );
    connection
        .kill(&pane, CallOptions::default())
        .expect("a second kill of a finished terminal");
    let unknown = PaneId::new(machine.clone(), "t9999");
    let gone = connection
        .kill(&unknown, CallOptions::default())
        .expect_err("an unknown terminal");
    assert_eq!(gone.kind, ErrorKind::NotFound, "{gone:?}");
    drop(watch);
    connection.close();
    assert!(core.shutdown().is_empty(), "nothing had to be killed");
}

/// A burst far bigger than the core keeps for a viewer reaches a viewer that is a little slower than the program,
/// whole (the same check the desktop made for its own client), and the connection is still usable afterwards.
///
/// The count of `z` is the count of lines: a repaint holds a few thousand lines at most, the burst 324,324.
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn a_flood_arrives_whole_in_explicit_acknowledgment_mode() {
    let core = IsolatedCore::start();
    let connection = core.connect();
    let watch = watch_of(&core, &connection);
    let machine = local_machine(&watch.world());
    let go = core.root.join("go");
    // The program waits for the viewer, so nothing is written before the attach.
    let script = format!(
        "while [ ! -e {} ]; do sleep 0.02; done; \
         yes 0123456789abcdefghijklmnopqrstuvwxyz | head -c 12000000; printf DOGR_DONE; sleep 30",
        go.display()
    );
    let mut options = RunOptions::shell(machine.clone());
    options.argv = vec!["sh".into(), "-c".into(), script];
    options.size = Some(Size { cols: 80, rows: 24 });
    let pane = connection
        .run(&options, CallOptions::default())
        .expect("terminal.run");
    let mut attachment = connection
        .attach(
            &pane,
            Size { cols: 80, rows: 24 },
            &desktop_options(),
            CallOptions::default(),
        )
        .expect("terminal.attach");
    std::fs::write(&go, "").unwrap();

    let started = Instant::now();
    let end = started + Duration::from_secs(90);
    let (mut lines, mut received, mut tail) = (0usize, 0usize, Vec::<u8>::new());
    'read: loop {
        assert!(
            Instant::now() < end,
            "the end of the burst never arrived ({received} bytes, {lines} lines)"
        );
        match attachment.recv_timeout(Duration::from_millis(100)) {
            Ok(StreamItem::Output(bytes)) => {
                received += bytes.len();
                lines += bytes.iter().filter(|b| **b == b'z').count();
                tail.extend_from_slice(&bytes);
                // A slow reader: every chunk costs a little time, as drawing and parsing do in the app.
                std::thread::sleep(Duration::from_micros(300));
                attachment.handle().acknowledge(bytes.len());
                if contains(&tail, "DOGR_DONE") {
                    break 'read;
                }
                let keep = tail.len().saturating_sub(8);
                tail.drain(..keep);
            }
            Ok(StreamItem::Ended(reason)) => panic!("the stream ended: {reason:?}"),
            Ok(_) | Err(_) => {}
        }
    }
    eprintln!(
        "flood: {received} bytes in {:?}, in flight at the end: {}",
        started.elapsed(),
        attachment.handle().in_flight()
    );
    assert_eq!(
        lines, 324_324,
        "the burst was cut: {lines} of 324,324 lines arrived in {received} bytes"
    );

    // The connection still answers on channel 0 and the stream is not stuck.
    let doc = connection
        .get(&machine, "live-workspaces", CallOptions::default())
        .expect("a call after the flood");
    assert_eq!(doc.version, 0);
    let _ = connection.kill(&pane, CallOptions::default());
    drop(attachment);
    drop(watch);
    connection.close();
    assert!(core.shutdown().is_empty(), "nothing had to be killed");
}

/// Both a state that is ready and a state that is closed are reported honestly: a connection to a core that is
/// stopped reports `Closed`, and a call on it fails with `Closed`, not with a timeout.
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn a_stopped_core_closes_the_connection() {
    let core = IsolatedCore::start();
    let connection = core.connect();
    assert!(core.hc(&["server", "stop"]), "stop the scratch core");
    let reason = connection.wait_closed(Duration::from_secs(15));
    assert!(reason.is_some(), "the connection noticed the stop");
    let error = connection
        .call("terminal.list", json!({}), CallOptions::default())
        .expect_err("a call on a closed connection");
    assert_eq!(error.kind, ErrorKind::Closed, "{error:?}");
    connection.close();
}

/// A machine is added through the core's own call, listed with its connection, gets a terminal that the watch shows
/// under that machine with the address `machine/tN`, answers a repeated or unreachable add with words a person can
/// act on, and is forgotten again. The "other machine" is a second scratch session reached through `sh -c`
/// (`via`), so no network and no real computer are touched. The persistent document of that machine is reached by
/// its id through this connection.
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn a_machine_is_added_listed_used_documented_and_removed() {
    let core = IsolatedCore::start();
    let other = format!("other-{}", std::process::id());
    core.adopt_peer(&other);
    let connection = core.connect();
    let watch = watch_of(&core, &connection);
    let host = local_machine(&watch.world());

    let request = AddMachine {
        name: Some("loop".to_owned()),
        session: Some(other.clone()),
        via: Some("sh -c".to_owned()),
        ..AddMachine::default()
    };
    let added = connection
        .add(&core.connection_id(), &request, CallOptions::default())
        .expect("machine.add through sh -c");
    assert_eq!(added.name, "loop");
    eprintln!("added: {}", serde_json::to_string(&added).unwrap());
    watch.refresh();
    let world = world_until(
        &watch,
        |w| {
            w.machines.len() == 2
                && w.machines
                    .iter()
                    .any(|m| m.name == "loop" && m.link == LinkState::Connected)
        },
        "the machine to show as connected",
    );
    let loop_machine = world
        .machines
        .iter()
        .find(|m| m.name == "loop")
        .unwrap()
        .clone();
    assert_eq!(loop_machine.origin, Origin::Proxied, "{loop_machine:?}");
    assert_ne!(
        loop_machine.id, host,
        "separate sessions are separate machines"
    );

    // The listing by the service agrees with the world.
    let listed = connection
        .list(&core.connection_id(), CallOptions::default())
        .expect("machine.list");
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[0].id, host, "the host machine comes first");
    assert!(listed.iter().any(|m| m.id == loop_machine.id));

    // A terminal started on that machine appears under it, addressed `machine/tN`.
    let mut options = RunOptions::shell(loop_machine.id.clone());
    options.argv = vec!["/bin/sleep".into(), "600".into()];
    options.labels = vec![
        ("herdr.space".to_owned(), "spr".to_owned()),
        ("herdr.tab".to_owned(), "tbr".to_owned()),
    ];
    let pane = connection
        .run(&options, CallOptions::default())
        .expect("terminal.run on the machine");
    assert!(
        pane.0.native.starts_with("loop/"),
        "a remote terminal is addressed `machine/tN`: {}",
        pane.0.native
    );
    assert_eq!(pane.0.machine, loop_machine.id);
    let world = world_until(
        &watch,
        |w| {
            w.machines.iter().any(|m| {
                m.id == loop_machine.id
                    && m.workspaces
                        .iter()
                        .flat_map(|s| &s.tabs)
                        .any(|t| t.panes.iter().any(|p| p.id == pane))
            })
        },
        "the remote terminal under its machine",
    );
    let on_host = world
        .machines
        .iter()
        .find(|m| m.id == host)
        .unwrap()
        .workspaces
        .iter()
        .flat_map(|s| &s.tabs)
        .any(|t| !t.panes.is_empty());
    assert!(!on_host, "it does not appear on this machine");

    // The remote machine's own document, routed by its id.
    let before = connection
        .get(&loop_machine.id, "live-workspaces", CallOptions::default())
        .expect("read the remote document");
    assert_eq!(before.version, 0);
    let saved = connection
        .compare_set(
            &loop_machine.id,
            "live-workspaces",
            0,
            &json!({"remote": true}),
            CallOptions::default(),
        )
        .expect("write the remote document");
    assert_eq!(saved.version, 1);
    let local = connection
        .get(&host, "live-workspaces", CallOptions::default())
        .expect("read the local document");
    assert_eq!(
        local.version, 0,
        "the connecting core's own document was not written"
    );

    // The program runs on the remote machine too.
    let reply = connection
        .exec(
            &loop_machine.id,
            &["/bin/echo".to_owned(), "remote".to_owned()],
            None,
            Duration::from_secs(10),
            CallOptions::default(),
        )
        .expect("machine.exec on the remote machine");
    assert_eq!(reply.stdout_text().trim(), "remote");

    // The same name again, and a target that cannot be reached, answer with words a person can act on.
    let again = connection
        .add(&core.connection_id(), &request, CallOptions::default())
        .expect_err("the name is taken");
    assert!(
        matches!(
            again.action,
            Some(ActionRequired::NameTaken | ActionRequired::AlreadyAdded)
        ),
        "{again:?}"
    );
    let nowhere = AddMachine {
        target: Some("dogr@127.0.0.1:1".to_owned()),
        name: Some("nowhere".to_owned()),
        ..AddMachine::default()
    };
    let refused = connection
        .add(&core.connection_id(), &nowhere, CallOptions::default())
        .expect_err("nothing listens on port 1");
    eprintln!("a refused target answers: {refused:?}");

    connection
        .kill(&pane, CallOptions::default())
        .expect("terminal.kill on the machine");
    connection
        .remove(&loop_machine.id, CallOptions::default())
        .expect("machine.rm");
    watch.refresh();
    world_until(
        &watch,
        |w| w.machines.iter().all(|m| m.name != "loop"),
        "the machine to be forgotten",
    );
    drop(watch);
    connection.close();
    assert!(core.shutdown().is_empty(), "nothing had to be killed");
}

/// The socket rules of `herdr::endpoint` name the socket a real core listens on, for the environment the core was
/// started in (a login with no `XDG_RUNTIME_DIR`, as on macOS).
// TEST:endpoint[the_rules_run_in_order]
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn the_endpoint_rules_find_the_scratch_core() {
    use std::os::unix::fs::FileTypeExt;
    let core = IsolatedCore::start();
    let var = |name: &str| {
        core.env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| std::path::PathBuf::from(value))
    };
    // `/run/user/<uid>` is looked for with the real user id, as the core does.
    let uid: u32 = String::from_utf8(
        std::process::Command::new("id")
            .arg("-u")
            .output()
            .expect("run id")
            .stdout,
    )
    .unwrap()
    .trim()
    .parse()
    .unwrap();
    let context = dogr_shell::herdr::endpoint::EndpointContext {
        xdg_state_home: var("XDG_STATE_HOME"),
        xdg_config_home: var("XDG_CONFIG_HOME"),
        home: var("HOME"),
        uid,
        ..Default::default()
    };
    let socket = context.socket(&core.session).unwrap();
    let kind = std::fs::symlink_metadata(&socket)
        .unwrap_or_else(|e| panic!("the rules named a path with nothing at it ({e}): {socket:?}"))
        .file_type();
    assert!(kind.is_socket(), "{socket:?} is not a socket");
    // The default session of this scratch setup is not running: its path is named, and nothing is there.
    let other = context.socket("not-started").unwrap();
    assert!(!other.exists(), "{other:?}");
    assert_ne!(other, socket);
}

/// An environment given at the start is added to the core's own (design D52, D55): the variables named arrive as given,
/// and the ones not named stay what the core has, so a start can put a folder first in `PATH` without losing the rest.
///
/// What the desktop relies on: it passes `TERM` and, for a terminal on this computer, a `PATH` with the folder of its
/// `dgrs` link in front, and a program must still see the core's `XDG_*` folders and `HOME`.
// TEST:herdr_live[an_environment_given_at_start_is_added_to_the_cores_own]
#[test]
#[ignore = "starts an isolated herdr-core session; set DOGR_SHELL_HC"]
fn an_environment_given_at_start_is_added_to_the_cores_own() {
    let core = IsolatedCore::start();
    let connection = core.connect();
    let watch = watch_of(&core, &connection);
    let machine = local_machine(&watch.world());
    // The core's own state folder, as it was started with.
    let state = core
        .env
        .iter()
        .find(|(k, _)| k == "XDG_STATE_HOME")
        .map(|(_, v)| v.to_string_lossy().into_owned())
        .expect("the scratch core has a state folder");
    let mut options = RunOptions::shell(machine);
    options.argv = shell_argv();
    options.size = Some(Size {
        cols: 120,
        rows: 30,
    });
    options.env = BTreeMap::from([
        ("DOGR_ENV_PROBE".to_owned(), "given-7".to_owned()),
        (
            "PATH".to_owned(),
            "/tmp/dogr-first:/usr/bin:/bin".to_owned(),
        ),
    ]);
    let pane = connection
        .run(&options, CallOptions::default())
        .expect("terminal.run with an environment");
    let attachment = connection
        .attach(
            &pane,
            Size {
                cols: 120,
                rows: 30,
            },
            &desktop_options(),
            CallOptions::default(),
        )
        .expect("terminal.attach");
    let mut reader = Reader {
        attachment,
        output: Vec::new(),
        ended: None,
    };
    let handle = reader.attachment.handle().clone();
    reader.until(|out| !out.is_empty(), "the first paint");
    // `printf` with `%s` makes the typed line differ from its own output, so only the values can match.
    handle
        .send(Input::Bytes(
            b"printf 'A=%s;B=%s;C=%s;\\n' \"$DOGR_ENV_PROBE\" \"$XDG_STATE_HOME\" \"$PATH\"\r"
                .to_vec(),
        ))
        .expect("type the command");
    // A given variable arrives as given, and the PATH is the given one, not the core's.
    reader.until(
        |out| contains(out, "A=given-7;"),
        "the variable the start named",
    );
    reader.until(
        |out| contains(out, &format!("B={state};")),
        "the core's own XDG_STATE_HOME, which the start did not name",
    );
    reader.until(
        |out| contains(out, "C=/tmp/dogr-first:/usr/bin:/bin;"),
        "the PATH the start gave",
    );
    connection
        .kill(&pane, CallOptions::default())
        .expect("terminal.kill");
    drop(watch);
    connection.close();
    assert!(core.shutdown().is_empty(), "nothing had to be killed");
}

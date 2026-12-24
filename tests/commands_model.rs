//! The data of the terminal commands, with no backend: the key vocabulary, the requests, the answers and the
//! envelope as JSON, and the terminal address. These are the shapes a script reads, so they are checked against
//! written-out JSON and not only round-tripped.
#![cfg(any(feature = "herdr", feature = "rex"))]

use std::collections::BTreeMap;
use std::time::Duration;

use dogr_shell::commands::{
    BackendRef, Command, CommandName, DEFAULT_WAIT_MS, ENVELOPE_SCHEMA, Envelope, ExecJob,
    ExecOutcome, FileSaved, HistoryCopied, Key, LayoutAction, LayoutPlacement, LayoutResult,
    LayoutSide, MachineAdd, MachineEntry, ReadKind, ReadOutput, ReadScope, Reply, TerminalEntry,
    WaitOutcome, WaitReason, WaitSpec, find_machine,
};
use dogr_shell::live::{StartOptions, Terminal};
use dogr_shell::{
    Activity, ActivityState, Axis, BackendKind, ConnectionId, Document, EXEC_DEFAULT_TIMEOUT,
    EXEC_SLACK, EditFile, Error, ErrorKind, ExecProgram, ExecReply, FILE_WRITE_TIMEOUT, FileText,
    HISTORY_TIMEOUT, HistoryAnchor, HistoryAround, HistoryCursor, HistoryFetch, HistoryHit,
    HistoryMetrics, HistoryPage, HistoryRange, HistoryRow, HistoryRun, HistorySearch,
    HistorySearchPage, HistoryState, HistoryTarget, LinkState, MACHINE_DIAL_TIMEOUT, MachineId,
    Origin, Pane, PaneId, ReadFile, Route, RouteKind, ScopedMachineId, Size, SizeOwner, TextEdit,
    WriteFile,
};
use serde_json::{Value, json};

/// The pane every entry in these tests shows.
fn pane() -> Pane {
    let machine = ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new("core-1"));
    Pane {
        id: PaneId::new(machine, "t1"),
        name: Some("build".into()),
        title: None,
        cwd: Some("/w".into()),
        program: None,
        foreground: None,
        activity: Activity {
            state: ActivityState::Idle,
            failed: false,
            since: None,
            turn: None,
        },
        size: None,
        size_owner: SizeOwner::Unknown,
        exited: None,
        labels: BTreeMap::from([("a".to_owned(), "1".to_owned())]),
    }
}

/// The terminal of [`pane`].
fn terminal() -> Terminal {
    Terminal::Herdr(pane().id)
}

/// Every command with an example, so that a test can go through all of them and a new command has to be added.
fn every_command() -> Vec<Command> {
    let mut options = StartOptions::new();
    options.argv = vec!["pi".into(), "--fast".into()];
    options.cwd = Some("/w".into());
    options.labels = vec![("a".into(), "1".into())];
    options.env.insert("TERM".into(), "xterm-256color".into());
    options.keep = true;
    vec![
        Command::Ls,
        Command::Get {
            terminal: terminal(),
        },
        Command::Run { options },
        Command::Kill {
            terminal: terminal(),
        },
        Command::Rm {
            terminal: terminal(),
        },
        Command::Label {
            terminal: terminal(),
            labels: vec![("a".into(), "1".into()), ("b".into(), String::new())],
        },
        Command::Keep {
            terminal: terminal(),
            keep: false,
        },
        Command::Send {
            terminal: terminal(),
            text: "ls".into(),
            submit: true,
        },
        Command::Keys {
            terminal: terminal(),
            keys: vec!["ctrl+c".parse().unwrap(), "enter".parse().unwrap()],
        },
        Command::Interrupt {
            terminal: terminal(),
        },
        Command::Read {
            terminal: terminal(),
            scope: ReadScope::Lines(40),
        },
        Command::Wait {
            terminal: terminal(),
            spec: WaitSpec {
                states: vec![ActivityState::Idle, ActivityState::Done],
                output: Some("ready".into()),
                timeout_ms: 5_000,
            },
        },
        Command::Layout {
            action: LayoutAction::Split {
                anchor: terminal(),
                placement: LayoutPlacement {
                    axis: Axis::Horizontal,
                    side: LayoutSide::After,
                    ratio: Some(0.25),
                },
            },
        },
        Command::MachineLs,
        Command::MachineAdd {
            add: MachineAdd {
                name: Some("box".into()),
                target: Some("me@box.example.test".into()),
                ..MachineAdd::default()
            },
        },
        Command::MachineRm {
            machine: "box".into(),
        },
        Command::MachineConnect {
            machine: "box".into(),
        },
        Command::MachineRename {
            machine: "box".into(),
            name: "shelf".into(),
        },
        Command::Exec {
            on: Some("box".into()),
            job: ExecJob {
                argv: vec!["git".into(), "status".into()],
                cwd: Some("/w".into()),
                env: BTreeMap::from([("A".to_owned(), "1".to_owned())]),
                input_base64: Some("aGk=".into()),
                timeout_ms: Some(5_000),
                ..ExecJob::default()
            },
        },
        Command::FileRead {
            on: Some("box".into()),
            file: ReadFile {
                path: "/etc/motd".into(),
                cwd: None,
                offset: Some(2),
                limit: Some(10),
            },
        },
        Command::DocGet {
            on: None,
            name: "notes".into(),
        },
        Command::DocSet {
            on: Some("box".into()),
            name: "notes".into(),
            version: 3,
            value: json!({"a": [1, 2]}),
        },
        Command::Put {
            terminal: terminal(),
            name: "shot.png".into(),
            // The bytes 0x89 0x50 0x4e 0x47 as base64.
            data_base64: "iVBORw==".into(),
        },
        Command::FileEdit {
            on: Some("box".into()),
            edit: EditFile {
                path: "notes.txt".into(),
                cwd: Some("/srv/app".into()),
                edits: vec![
                    TextEdit {
                        old: "a".into(),
                        new: "b".into(),
                    },
                    TextEdit {
                        old: "gone\n".into(),
                        new: String::new(),
                    },
                ],
            },
        },
        Command::FileWrite {
            on: Some("box".into()),
            file: WriteFile {
                path: "out.bin".into(),
                cwd: Some("/srv/app".into()),
                replace: true,
            },
            // The bytes 0x89 0x50 0x4e 0x47 as base64.
            data_base64: "iVBORw==".into(),
        },
        Command::HistoryInfo {
            terminal: terminal(),
            size: history_size(),
        },
        Command::History {
            terminal: terminal(),
            size: history_size(),
            fetch: HistoryFetch {
                target: HistoryTarget::Around(HistoryAround::VisualRow(500)),
                limit: Some(50),
            },
        },
        Command::HistoryCopy {
            terminal: terminal(),
            cols: 80,
            range: HistoryRange {
                start: HistoryAnchor {
                    seq: 40,
                    sub_wrap: 1,
                },
                start_col: 2,
                end: HistoryAnchor::line(41),
                end_col: 9,
            },
        },
        Command::HistorySearch {
            terminal: terminal(),
            search: {
                let mut search = HistorySearch::new("needle");
                search.before = Some(HistoryCursor {
                    seq: 880,
                    byte_offset: 0,
                });
                search.cols = Some(80);
                search
            },
        },
        Command::ResumeArgs {
            terminal: terminal(),
            names: vec!["--session".into()],
        },
    ]
}

/// The grid every history example asks for.
fn history_size() -> Size {
    Size { cols: 80, rows: 24 }
}

/// The answer that goes with a command.
///
/// * `command` - the command.
fn reply_to(command: &Command) -> Reply {
    match command {
        Command::Ls => Reply::Ls(vec![TerminalEntry::new(terminal(), pane())]),
        Command::Get { .. } => Reply::Get(TerminalEntry::new(terminal(), pane())),
        Command::Run { .. } => Reply::Run(terminal()),
        Command::Kill { .. } => Reply::Kill,
        Command::Rm { .. } => Reply::Rm,
        Command::Label { .. } => Reply::Label,
        Command::Keep { .. } => Reply::Keep,
        Command::Send { .. } => Reply::Send,
        Command::Keys { .. } => Reply::Keys,
        Command::Interrupt { .. } => Reply::Interrupt,
        Command::Read { .. } => Reply::Read(ReadOutput {
            text: "one\ntwo".into(),
            kind: ReadKind::History,
            complete: true,
            note: None,
        }),
        Command::Wait { .. } => Reply::Wait(WaitOutcome {
            reason: WaitReason::State,
            state: Some(ActivityState::Idle),
            exit_code: None,
            signal: None,
            waited_ms: 1_200,
        }),
        Command::Layout { .. } => Reply::Layout(LayoutResult::Split {
            terminal: terminal(),
        }),
        Command::MachineLs => Reply::MachineLs(vec![machine_entry()]),
        Command::MachineAdd { .. } => Reply::MachineAdd(machine_entry()),
        Command::MachineRm { .. } => Reply::MachineRm,
        Command::MachineConnect { .. } => Reply::MachineConnect(machine_entry()),
        Command::MachineRename { .. } => Reply::MachineRename(machine_entry()),
        Command::Exec { .. } => Reply::Exec(ExecOutcome {
            code: Some(0),
            stdout: "ok\n".into(),
            elapsed_ms: 12,
            ..ExecOutcome::default()
        }),
        Command::FileRead { .. } => Reply::FileRead(FileText {
            text: "a\nb\n".into(),
            first: 2,
            last: 3,
            lines: 9,
        }),
        Command::DocGet { .. } => Reply::DocGet(Document {
            version: 3,
            value: json!({"a": 1}),
        }),
        Command::DocSet { .. } => Reply::DocSet(Document {
            version: 4,
            value: json!({"a": [1, 2]}),
        }),
        Command::FileEdit { .. } => Reply::FileEdit(FileSaved {
            path: "/srv/app/notes.txt".into(),
            bytes: 12,
        }),
        Command::FileWrite { .. } => Reply::FileWrite(FileSaved {
            path: "/srv/app/out.bin".into(),
            bytes: 4,
        }),
        Command::Put { .. } => Reply::Put(FileSaved {
            path: "/home/u/.local/share/herdr/put/t1/shot.png".into(),
            bytes: 4,
        }),
        Command::HistoryInfo { .. } => Reply::HistoryInfo(HistoryMetrics {
            alt_screen: false,
            base_seq: 3,
            live_start_seq: 41,
            progress: None,
            state: HistoryState::Ok,
            total_visual_rows: Some(120),
        }),
        Command::History { .. } => Reply::History(HistoryPage {
            rows: vec![HistoryRow {
                seq: 40,
                sub_wrap: 0,
                wrapped_next: false,
                cells: 5,
                runs: vec![HistoryRun {
                    text: "hello".into(),
                    style: 0,
                    link: None,
                }],
            }],
            styles: vec![dogr_shell::HistoryStyle {
                fg: dogr_shell::HistoryColor::Default,
                bg: None,
                uc: None,
                flags: 0,
            }],
            links: vec![],
            clamped: false,
            has_more_before: true,
            has_more_after: false,
            head_anchor: Some(HistoryAnchor::line(40)),
            tail_anchor: Some(HistoryAnchor::line(40)),
            first_visual_row: Some(119),
            total_visual_rows: Some(120),
            live_start_seq: 41,
        }),
        Command::HistoryCopy { .. } => Reply::HistoryCopy(HistoryCopied {
            text: "ror\nsecond".into(),
        }),
        Command::HistorySearch { .. } => Reply::HistorySearch(HistorySearchPage {
            items: vec![HistoryHit {
                seq: 900,
                byte_start: 4,
                byte_end: 10,
                preview: "a needle here".into(),
                preview_start: 2,
                preview_end: 8,
                sub_wrap: Some(0),
                visual_row: None,
            }],
            done: false,
            next_before: Some(HistoryCursor {
                seq: 900,
                byte_offset: 4,
            }),
            found: Some(1),
            scanned_lines: 4000,
        }),
        // No command at all is the answer that is easiest to lose on the way through JSON.
        Command::ResumeArgs { .. } => Reply::ResumeArgs { resume: None },
        _ => unreachable!("a new command needs an example here"),
    }
}

/// A machine of the list, with everything a person's name could be in.
fn machine_entry() -> MachineEntry {
    MachineEntry {
        id: "box-id".into(),
        name: "build box".into(),
        host: Some("box.example.test".into()),
        origin: Origin::Proxied,
        route: Some(Route {
            target: "me@box.example.test".into(),
            kind: RouteKind::Ssh,
        }),
        endpoints: Vec::new(),
        link: Some(LinkState::Unreachable),
        link_detail: Some("no route to box.example.test".into()),
        version: Some("1.2.3".into()),
        temporary: false,
    }
}

/// The backend every envelope in these tests names.
fn backend() -> BackendRef {
    BackendRef {
        kind: BackendKind::Herdr,
        version: Some("9.9.9".into()),
        transport: "unix-socket".into(),
        connection: None,
    }
}

/// A key is read leniently and written in one canonical form that reads back as the same key.
// TEST:commands_model[keys_parse_and_print_in_one_canonical_form]
#[test]
fn keys_parse_and_print_in_one_canonical_form() {
    let cases = [
        ("ctrl+c", "ctrl+c"),
        ("CTRL+C", "ctrl+c"),
        ("shift+ctrl+alt+x", "ctrl+alt+shift+x"),
        ("enter", "enter"),
        ("return", "enter"),
        ("escape", "esc"),
        ("esc", "esc"),
        ("pgup", "pageup"),
        ("page_down", "pagedown"),
        ("del", "delete"),
        ("shift+f5", "shift+f5"),
        ("f12", "f12"),
        ("space", "space"),
        ("7", "7"),
        ("  up ", "up"),
    ];
    for (typed, canonical) in cases {
        let key: Key = typed.parse().unwrap_or_else(|e| panic!("{typed}: {e:?}"));
        assert_eq!(key.to_string(), canonical, "{typed}");
        assert_eq!(canonical.parse::<Key>().unwrap(), key, "{typed}");
        // In JSON a key is its text.
        assert_eq!(serde_json::to_value(key).unwrap(), json!(canonical));
        assert_eq!(
            serde_json::from_value::<Key>(json!(canonical)).unwrap(),
            key
        );
    }
}

/// A name outside the subset the two backends share is refused, never guessed.
// TEST:commands_model[keys_outside_the_subset_are_refused]
#[test]
fn keys_outside_the_subset_are_refused() {
    for bad in [
        "",
        "+",
        "ctrl+",
        "ctrl+ctrl+c",
        "meta+c",
        "f0",
        "f13",
        "f1x",
        "[Slash]",
        "ctrl+shift",
        "é",
        "cc",
        "ctrl c",
        "ctrl++c",
        "alt+option",
    ] {
        let error = bad.parse::<Key>().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol, "{bad:?}");
        assert!(
            serde_json::from_value::<Key>(json!(bad)).is_err(),
            "{bad:?}"
        );
    }
}

/// A key becomes the event Rex's `block.event` takes: the W3C key name, the modifiers in Rex's order, and no text
/// when control or alt is held.
// TEST:commands_model[a_key_becomes_the_rex_key_event]
#[test]
fn a_key_becomes_the_rex_key_event() {
    let event = |text: &str| text.parse::<Key>().unwrap().rex_event();
    assert_eq!(
        event("ctrl+c"),
        json!({"key": "key_c", "mods": "ctrl", "consumed_mods": "", "text": "",
               "unshifted_codepoint": 99, "composing": false, "action": "press"})
    );
    assert_eq!(
        event("enter"),
        json!({"key": "enter", "mods": "", "consumed_mods": "", "text": "\r",
               "unshifted_codepoint": 13, "composing": false, "action": "press"})
    );
    // Rex lists shift, ctrl, alt in that order, whatever order the key was typed in.
    assert_eq!(event("alt+ctrl+shift+left")["mods"], "shift+ctrl+alt");
    assert_eq!(event("left")["key"], "arrow_left");
    assert_eq!(event("pageup")["key"], "page_up");
    assert_eq!(event("5")["key"], "digit_5");
    assert_eq!(event("5")["text"], "5");
    // Shift turns a letter into its capital, and says that shift was used up for it.
    let capital = event("shift+a");
    assert_eq!(capital["text"], "A");
    assert_eq!(capital["consumed_mods"], "shift");
    assert_eq!(event("f5")["key"], "f5");
}

/// Every name has a variant, the names are what JSON and the command line use, and only the commands that change
/// something say so.
// TEST:commands_model[every_command_has_a_name_and_one_variant_each]
#[test]
fn every_command_has_a_name_and_one_variant_each() {
    let commands = every_command();
    let names: Vec<CommandName> = commands.iter().map(Command::name).collect();
    assert_eq!(names, CommandName::ALL);
    let texts: Vec<&str> = names.iter().map(|n| n.as_str()).collect();
    assert_eq!(
        texts,
        [
            "ls",
            "get",
            "run",
            "kill",
            "rm",
            "label",
            "keep",
            "send",
            "keys",
            "interrupt",
            "read",
            "wait",
            "layout",
            "machine_ls",
            "machine_add",
            "machine_rm",
            "machine_connect",
            "machine_rename",
            "exec",
            "file_read",
            "doc_get",
            "doc_set",
            "put",
            "file_edit",
            "file_write",
            "history_info",
            "history",
            "history_copy",
            "history_search",
            "resume_args"
        ]
    );
    for command in &commands {
        let value = serde_json::to_value(command).unwrap();
        assert_eq!(value["command"], command.name().as_str());
        assert_eq!(reply_to(command).name(), command.name());
    }
    let changing: Vec<&str> = names
        .iter()
        .filter(|n| n.changes())
        .map(|n| n.as_str())
        .collect();
    assert_eq!(
        changing,
        [
            "run",
            "kill",
            "rm",
            "label",
            "keep",
            "send",
            "keys",
            "interrupt",
            "layout",
            "machine_add",
            "machine_rm",
            "machine_connect",
            "machine_rename",
            "exec",
            "doc_set",
            "put",
            "file_edit",
            "file_write"
        ]
    );
}

/// A request is written as one object with the command name and its fields, and reads back as the same value.
// TEST:commands_model[every_command_round_trips_through_json]
#[test]
fn every_command_round_trips_through_json() {
    for command in every_command() {
        let value = serde_json::to_value(&command).unwrap();
        let back: Command = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(back, command, "{value}");
        let reply = reply_to(&command);
        let value = serde_json::to_value(&reply).unwrap();
        assert_eq!(
            serde_json::from_value::<Reply>(value.clone()).unwrap(),
            reply,
            "{value}"
        );
    }
    // The shapes a script writes by hand.
    let send: Command = serde_json::from_value(json!({
        "command": "send", "terminal": {"herdr": {"machine": {"connection": "c1", "machine": "core-1"},
        "native": "t1"}}, "text": "hi"
    }))
    .unwrap();
    // `submit` defaults to true.
    assert!(matches!(send, Command::Send { submit: true, .. }));
    let run: Command = serde_json::from_value(json!({"command": "run"})).unwrap();
    assert_eq!(
        run,
        Command::Run {
            options: StartOptions::new()
        }
    );
    assert!(serde_json::from_value::<Command>(json!({"command": "fly"})).is_err());
    assert!(serde_json::from_value::<Command>(json!({"command": "keys", "terminal": 1})).is_err());
}

/// The three ways to read are written as plain words and a one-key object, and a request that names none reads the
/// backend's default.
// TEST:commands_model[a_read_scope_round_trips_through_json]
#[test]
fn a_read_scope_round_trips_through_json() {
    for (scope, json) in [
        (ReadScope::Default, json!("default")),
        (ReadScope::Lines(40), json!({"lines": 40})),
        (ReadScope::All, json!("all")),
    ] {
        assert_eq!(serde_json::to_value(scope).unwrap(), json);
        assert_eq!(serde_json::from_value::<ReadScope>(json).unwrap(), scope);
    }
    assert_eq!(ReadScope::default(), ReadScope::Default);
    assert!(serde_json::from_value::<ReadScope>(json!("some")).is_err());
    assert!(serde_json::from_value::<ReadScope>(json!({"lines": -1})).is_err());
    // A script that leaves the scope out gets the default.
    let read: Command = serde_json::from_value(json!({
        "command": "read", "terminal": {"herdr": {"machine": {"connection": "c1", "machine": "core-1"},
        "native": "t1"}}
    }))
    .unwrap();
    assert_eq!(
        read,
        Command::Read {
            terminal: terminal(),
            scope: ReadScope::Default
        }
    );
}

/// An answer to `read` carries the text, what was read and whether it is whole; the note is left out when empty.
// TEST:commands_model[a_read_output_round_trips_through_json]
#[test]
fn a_read_output_round_trips_through_json() {
    let whole = ReadOutput {
        text: "a\nb".into(),
        kind: ReadKind::Screen,
        complete: true,
        note: None,
    };
    let value = serde_json::to_value(&whole).unwrap();
    assert_eq!(
        value,
        json!({"text": "a\nb", "kind": "screen", "complete": true})
    );
    assert_eq!(serde_json::from_value::<ReadOutput>(value).unwrap(), whole);
    let partial = ReadOutput {
        text: String::new(),
        kind: ReadKind::All,
        complete: false,
        note: Some("working".into()),
    };
    let value = serde_json::to_value(&partial).unwrap();
    assert_eq!(value["kind"], "all");
    assert_eq!(value["note"], "working");
    assert_eq!(
        serde_json::from_value::<ReadOutput>(value).unwrap(),
        partial
    );
}

/// A wait is written with the activities as plain words; a request that leaves the spec out waits for the program's
/// ending with the default limit, and one that leaves the limit out gets the default.
// TEST:commands_model[a_wait_spec_round_trips_through_json]
#[test]
fn a_wait_spec_round_trips_through_json() {
    let spec = WaitSpec {
        states: vec![ActivityState::Idle, ActivityState::Blocked],
        output: Some("done".into()),
        timeout_ms: 2_500,
    };
    let value = serde_json::to_value(&spec).unwrap();
    assert_eq!(
        value,
        json!({"states": ["idle", "blocked"], "output": "done", "timeout_ms": 2500})
    );
    assert_eq!(serde_json::from_value::<WaitSpec>(value).unwrap(), spec);
    // Nothing set: the program's ending alone, with the default limit, and no empty fields in the text.
    let exit = WaitSpec::exit();
    assert_eq!(exit, WaitSpec::default());
    assert_eq!(
        serde_json::to_value(&exit).unwrap(),
        json!({"timeout_ms": DEFAULT_WAIT_MS})
    );
    assert_eq!(serde_json::from_value::<WaitSpec>(json!({})).unwrap(), exit);
    let wait: Command = serde_json::from_value(json!({
        "command": "wait", "terminal": {"herdr": {"machine": {"connection": "c1", "machine": "core-1"},
        "native": "t1"}}
    }))
    .unwrap();
    assert_eq!(
        wait,
        Command::Wait {
            terminal: terminal(),
            spec: WaitSpec::exit()
        }
    );
    assert!(serde_json::from_value::<WaitSpec>(json!({"states": ["asleep"]})).is_err());
}

/// Only an activity a wait can hold on to is accepted, and a limit of zero is not.
// TEST:commands_model[a_wait_spec_is_checked]
#[test]
fn a_wait_spec_is_checked() {
    let with = |states: Vec<ActivityState>, timeout_ms| WaitSpec {
        states,
        output: None,
        timeout_ms,
    };
    for ok in [
        ActivityState::Idle,
        ActivityState::Done,
        ActivityState::Blocked,
    ] {
        assert!(with(vec![ok], 1).check().is_ok());
    }
    assert!(WaitSpec::exit().check().is_ok());
    for bad in [ActivityState::Working, ActivityState::Unknown] {
        let error = with(vec![bad], 1).check().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol);
    }
    assert_eq!(
        with(vec![], 0).check().unwrap_err().kind,
        ErrorKind::Protocol
    );
}

/// An answer to `wait` says why it ended; what the backend does not know is left out.
// TEST:commands_model[a_wait_outcome_round_trips_through_json]
#[test]
fn a_wait_outcome_round_trips_through_json() {
    let exit = WaitOutcome {
        reason: WaitReason::Exit,
        state: None,
        exit_code: Some(2),
        signal: None,
        waited_ms: 40,
    };
    let value = serde_json::to_value(&exit).unwrap();
    assert_eq!(
        value,
        json!({"reason": "exit", "exit_code": 2, "waited_ms": 40})
    );
    assert_eq!(serde_json::from_value::<WaitOutcome>(value).unwrap(), exit);
    for (reason, word) in [
        (WaitReason::State, "state"),
        (WaitReason::Output, "output"),
        (WaitReason::Timeout, "timeout"),
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), json!(word));
    }
}

/// A layout change is written with a `kind`, and what is not given (an even split) is left out.
// TEST:commands_model[a_layout_action_round_trips_through_json]
#[test]
fn a_layout_action_round_trips_through_json() {
    let place = LayoutPlacement {
        axis: Axis::Vertical,
        side: LayoutSide::Before,
        ratio: None,
    };
    let rex = |block: &str| Terminal::Rex {
        session: "session:s1".into(),
        block: block.into(),
    };
    let actions = [
        LayoutAction::Split {
            anchor: rex("block:a"),
            placement: place,
        },
        LayoutAction::Move {
            terminal: rex("block:a"),
            anchor: rex("block:b"),
            placement: LayoutPlacement {
                ratio: Some(0.25),
                ..place
            },
        },
        LayoutAction::Swap {
            first: rex("block:a"),
            second: rex("block:b"),
        },
        LayoutAction::Resize {
            before: rex("block:a"),
            after: rex("block:b"),
            axis: Axis::Horizontal,
            ratio: 0.75,
        },
        LayoutAction::NewWindow {
            terminal: rex("block:a"),
        },
    ];
    let kinds: Vec<String> = actions
        .iter()
        .map(|a| {
            let value = serde_json::to_value(a).unwrap();
            assert_eq!(
                serde_json::from_value::<LayoutAction>(value.clone()).unwrap(),
                *a
            );
            value["kind"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(kinds, ["split", "move", "swap", "resize", "new_window"]);
    let split = serde_json::to_value(&actions[0]).unwrap();
    assert_eq!(
        split["placement"],
        json!({"axis": "vertical", "side": "before"}),
        "an even split has no ratio"
    );
    let moved = serde_json::to_value(&actions[1]).unwrap();
    assert_eq!(moved["placement"]["ratio"], 0.25);
    // The whole request, as a script writes it.
    let request: Command = serde_json::from_value(json!({
        "command": "layout",
        "action": {"kind": "swap",
            "first": {"rex": {"session": "session:s1", "block": "block:a"}},
            "second": {"rex": {"session": "session:s1", "block": "block:b"}}}
    }))
    .unwrap();
    assert_eq!(request.name(), CommandName::Layout);
    assert!(
        serde_json::from_value::<LayoutAction>(json!({"kind": "rotate"})).is_err(),
        "an unknown kind is refused"
    );
}

/// The safety check of the command line asks every terminal a change names, so the list has all of them in order.
// TEST:commands_model[a_layout_action_names_its_terminals]
#[test]
fn a_layout_action_names_its_terminals() {
    let rex = |block: &str| Terminal::Rex {
        session: "session:s1".into(),
        block: block.into(),
    };
    let place = LayoutPlacement {
        axis: Axis::Horizontal,
        side: LayoutSide::After,
        ratio: None,
    };
    let (a, b) = (rex("block:a"), rex("block:b"));
    let named = |action: LayoutAction| -> Vec<String> {
        action.terminals().iter().map(|t| t.to_string()).collect()
    };
    assert_eq!(
        named(LayoutAction::Split {
            anchor: a.clone(),
            placement: place
        }),
        ["rex:session:s1/block:a"]
    );
    assert_eq!(
        named(LayoutAction::Move {
            terminal: a.clone(),
            anchor: b.clone(),
            placement: place
        }),
        ["rex:session:s1/block:a", "rex:session:s1/block:b"]
    );
    assert_eq!(
        named(LayoutAction::Swap {
            first: b.clone(),
            second: a.clone()
        }),
        ["rex:session:s1/block:b", "rex:session:s1/block:a"]
    );
    assert_eq!(
        named(LayoutAction::Resize {
            before: a.clone(),
            after: b,
            axis: Axis::Vertical,
            ratio: 0.5
        }),
        ["rex:session:s1/block:a", "rex:session:s1/block:b"]
    );
    assert_eq!(
        named(LayoutAction::NewWindow { terminal: a }),
        ["rex:session:s1/block:a"]
    );
}

/// An answer to a layout change says which terminal it started, and only a split and a new window start one.
// TEST:commands_model[a_layout_result_round_trips_through_json]
#[test]
fn a_layout_result_round_trips_through_json() {
    let new = Terminal::Rex {
        session: "session:s1".into(),
        block: "block:n".into(),
    };
    let results = [
        LayoutResult::Split {
            terminal: new.clone(),
        },
        LayoutResult::Move,
        LayoutResult::Swap,
        LayoutResult::Resize,
        LayoutResult::NewWindow {
            window: "window:w".into(),
            terminal: new.clone(),
        },
    ];
    for result in &results {
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(
            serde_json::from_value::<LayoutResult>(value).unwrap(),
            *result
        );
    }
    assert_eq!(
        serde_json::to_value(&results[1]).unwrap(),
        json!({"kind": "move"})
    );
    let started: Vec<bool> = results.iter().map(|r| r.started().is_some()).collect();
    assert_eq!(started, [true, false, false, false, true]);
    assert_eq!(results[4].started(), Some(&new));
    // As an envelope, the kind sits inside `result`.
    let envelope = Envelope::new(
        backend(),
        CommandName::Layout,
        Ok(Reply::Layout(results[0].clone())),
    );
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["command"], "layout");
    assert_eq!(value["result"]["kind"], "split");
}

/// A machine entry has the facts of a machine list and no terminals, its JSON leaves out what is not known, and the
/// redacted copy names no real machine, host, address or reason.
// TEST:commands_model[a_machine_entry_has_no_terminals_and_is_redacted]
#[test]
fn a_machine_entry_has_no_terminals_and_is_redacted() {
    let entry = machine_entry();
    let value = serde_json::to_value(&entry).unwrap();
    assert_eq!(
        value,
        json!({"id": "box-id", "name": "build box", "host": "box.example.test", "origin": "proxied",
               "route": {"target": "me@box.example.test", "kind": "ssh"}, "link": "unreachable",
               "link_detail": "no route to box.example.test", "version": "1.2.3", "temporary": false})
    );
    assert!(
        value.get("workspaces").is_none(),
        "a list has no terminals to show"
    );
    assert_eq!(
        serde_json::from_value::<MachineEntry>(value).unwrap(),
        entry
    );
    // What is not known is not written.
    let bare = MachineEntry {
        host: None,
        route: None,
        link_detail: None,
        version: None,
        ..entry.clone()
    };
    let value = serde_json::to_value(&bare).unwrap();
    for key in ["host", "route", "link_detail", "version"] {
        assert!(value.get(key).is_none(), "{key}");
    }

    let host = MachineEntry {
        id: "core-1".into(),
        name: "my laptop".into(),
        origin: Origin::Host,
        route: None,
        link: Some(LinkState::Connected),
        link_detail: None,
        ..entry.clone()
    };
    let list = vec![host, entry.clone()];
    let redacted = MachineEntry::redact_all(&list);
    let text = serde_json::to_string(&redacted).unwrap();
    for secret in [
        "box-id",
        "build box",
        "box.example.test",
        "me@",
        "core-1",
        "my laptop",
    ] {
        assert!(!text.contains(secret), "{secret} is still there: {text}");
    }
    // What is not personal stays: the kind of route, the link, the version and the origin.
    assert_eq!(redacted[1].origin, Origin::Proxied);
    assert_eq!(redacted[1].link, Some(LinkState::Unreachable));
    assert_eq!(redacted[1].version.as_deref(), Some("1.2.3"));
    assert_eq!(redacted[1].route.as_ref().unwrap().kind, RouteKind::Ssh);
    assert_ne!(redacted[0].id, redacted[1].id);
    // The same list always gives the same output, and the input is untouched.
    assert_eq!(redacted, MachineEntry::redact_all(&list));
    assert_eq!(list[1], entry);
}

/// A Rex host-list entry has addresses and no link state: its JSON says so without a made-up state, it reads back as
/// the same entry, and the redacted copy hides every address while it keeps the origin.
// TEST:commands_model[an_address_book_entry_has_endpoints_and_no_link]
#[test]
fn an_address_book_entry_has_endpoints_and_no_link() {
    let entry = MachineEntry {
        id: "host:1234".into(),
        name: "studio".into(),
        host: None,
        origin: Origin::AddressBook,
        route: None,
        endpoints: vec![
            "studio.example.test".into(),
            "unix:///tmp/studio.sock".into(),
        ],
        link: None,
        link_detail: None,
        version: None,
        temporary: false,
    };
    let value = serde_json::to_value(&entry).unwrap();
    assert_eq!(
        value,
        json!({"id": "host:1234", "name": "studio", "origin": "address_book",
               "endpoints": ["studio.example.test", "unix:///tmp/studio.sock"], "temporary": false})
    );
    assert!(
        value.get("link").is_none(),
        "a link that is not known is not written"
    );
    assert_eq!(
        serde_json::from_value::<MachineEntry>(value).unwrap(),
        entry
    );

    let redacted = MachineEntry::redact_all(std::slice::from_ref(&entry));
    let text = serde_json::to_string(&redacted).unwrap();
    for secret in ["host:1234", "studio", "example.test", "/tmp/"] {
        assert!(!text.contains(secret), "{secret} is still there: {text}");
    }
    assert_eq!(redacted[0].origin, Origin::AddressBook);
    assert_eq!(redacted[0].link, None);
    assert_eq!(redacted[0].endpoints.len(), 2);
    assert_ne!(redacted[0].endpoints[0], redacted[0].endpoints[1]);
}

/// The file and document requests are written as plain objects and a script can leave out what it does not need.
// TEST:commands_model[a_file_and_a_document_request_are_plain_objects]
#[test]
fn a_file_and_a_document_request_are_plain_objects() {
    let read: Command = serde_json::from_value(json!({
        "command": "file_read", "file": {"path": "/etc/motd"}
    }))
    .unwrap();
    assert_eq!(
        read,
        Command::FileRead {
            on: None,
            file: ReadFile {
                path: "/etc/motd".into(),
                cwd: None,
                offset: None,
                limit: None,
            },
        }
    );
    // A request that names no path is not a request.
    assert!(
        serde_json::from_value::<Command>(json!({"command": "file_read", "file": {}})).is_err()
    );
    let doc: Command =
        serde_json::from_value(json!({"command": "doc_get", "on": "box", "name": "notes"}))
            .unwrap();
    assert_eq!(
        doc,
        Command::DocGet {
            on: Some("box".into()),
            name: "notes".into()
        }
    );
    // The answers: the lines keep their line ends, and a document that was never written has a `null` value.
    let answer = serde_json::to_value(reply_to(&read)).unwrap();
    assert_eq!(answer["command"], "file_read");
    assert_eq!(answer["result"]["text"], "a\nb\n");
    let never = Reply::DocGet(Document {
        version: 0,
        value: Value::Null,
    });
    assert_eq!(
        serde_json::from_value::<Reply>(serde_json::to_value(&never).unwrap()).unwrap(),
        never
    );
}

/// A job becomes the library's request with every field carried over, and what cannot be a request is refused
/// before anything is sent.
// TEST:commands_model[an_exec_job_becomes_a_request_or_is_refused]
#[test]
fn an_exec_job_becomes_a_request_or_is_refused() {
    let job = ExecJob {
        argv: vec!["git".into(), "status".into()],
        cwd: Some("/w".into()),
        env: BTreeMap::from([("A".to_owned(), "1".to_owned())]),
        input_base64: Some("aGk=".into()),
        timeout_ms: Some(5_000),
        ..ExecJob::default()
    };
    let request = job.to_request().unwrap();
    assert_eq!(
        request.program,
        ExecProgram::Argv(vec!["git".into(), "status".into()])
    );
    assert_eq!(request.cwd.as_deref(), Some("/w"));
    assert_eq!(request.env.get("A").map(String::as_str), Some("1"));
    assert_eq!(request.input, b"hi");
    assert_eq!(request.timeout, Duration::from_secs(5));
    // A line stands for the shell's own `sh -c`.
    let line = ExecJob {
        line: Some("ls | wc -l".into()),
        ..ExecJob::default()
    };
    let request = line.to_request().unwrap();
    assert_eq!(request.program, ExecProgram::Line("ls | wc -l".into()));
    assert_eq!(request.timeout, EXEC_DEFAULT_TIMEOUT);
    // `set_input` is the way to put bytes in: it writes the base64 a script would have written.
    let mut with_input = ExecJob::default();
    with_input.set_input(b"hi");
    assert_eq!(with_input.input_base64.as_deref(), Some("aGk="));
    // Every one of these is a request the person must change; the library names them as invalid input.
    let argv = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let bad = [
        ExecJob::default(),
        ExecJob {
            argv: argv(&["ls"]),
            line: Some("ls".into()),
            ..ExecJob::default()
        },
        ExecJob {
            argv: argv(&[""]),
            ..ExecJob::default()
        },
        ExecJob {
            line: Some("  ".into()),
            ..ExecJob::default()
        },
        ExecJob {
            argv: argv(&["ls"]),
            input_base64: Some("not base64!".into()),
            ..ExecJob::default()
        },
        ExecJob {
            argv: argv(&["ls"]),
            timeout_ms: Some(0),
            ..ExecJob::default()
        },
        ExecJob {
            argv: argv(&["ls"]),
            env: BTreeMap::from([("A=B".to_owned(), "1".to_owned())]),
            ..ExecJob::default()
        },
        ExecJob {
            argv: argv(&["ls"]),
            cwd: Some(String::new()),
            ..ExecJob::default()
        },
    ];
    for job in bad {
        let error = job.to_request().unwrap_err();
        assert_eq!(
            error.action,
            Some(dogr_shell::ActionRequired::InvalidInput),
            "{job:?}: {error:?}"
        );
    }
}

/// An exec request is a plain object a script can write by hand, and the answer keeps the exact bytes only when the
/// text would lose something.
// TEST:commands_model[an_exec_outcome_keeps_bytes_that_are_not_text]
#[test]
fn an_exec_outcome_keeps_bytes_that_are_not_text() {
    let command: Command =
        serde_json::from_value(json!({"command": "exec", "job": {"argv": ["echo", "hi"]}}))
            .unwrap();
    assert_eq!(
        command,
        Command::Exec {
            on: None,
            job: ExecJob {
                argv: vec!["echo".into(), "hi".into()],
                ..ExecJob::default()
            },
        }
    );
    // Text goes through as text, and no base64 copy is written next to it.
    let plain = ExecOutcome::from_reply(&ExecReply {
        code: Some(0),
        stdout: "héllo\n".into(),
        elapsed: Duration::from_millis(12),
        ..ExecReply::default()
    });
    assert_eq!(plain.stdout, "héllo\n");
    assert!(plain.stdout_base64.is_none() && plain.stderr_base64.is_none());
    assert!(plain.success());
    assert_eq!(plain.elapsed_ms, 12);
    let value = serde_json::to_value(&plain).unwrap();
    assert!(value.get("stdout_base64").is_none() && value.get("code").is_some());
    // A byte that is not text is replaced in the text and kept exactly beside it.
    let raw = ExecOutcome::from_reply(&ExecReply {
        code: Some(1),
        stdout: vec![b'a', 0xff, b'b'],
        stderr: b"bad".to_vec(),
        ..ExecReply::default()
    });
    assert_eq!(raw.stdout, "a\u{fffd}b");
    assert_eq!(raw.stdout_base64.as_deref(), Some("Yf9i"));
    assert!(raw.stderr_base64.is_none());
    assert_eq!(raw.stdout_bytes().unwrap(), vec![b'a', 0xff, b'b']);
    assert_eq!(raw.stderr_bytes().unwrap(), b"bad");
    assert!(!raw.success());
    // Damaged base64 (a file edited by hand) is reported as no bytes, never as half of them.
    let damaged = ExecOutcome {
        stdout_base64: Some("***".into()),
        ..ExecOutcome::default()
    };
    assert!(damaged.stdout_bytes().is_none());
    // Neither a code nor a time limit ended it: not a success.
    assert!(!ExecOutcome::default().success());
    let timed = ExecOutcome {
        code: Some(0),
        timed_out: true,
        ..ExecOutcome::default()
    };
    assert!(!timed.success());
}

/// A command that may take longer than the usual step says how long it needs: a program waits for its own limit and a
/// little more, a machine that is dialled for 90 seconds, the rest for nothing special.
// TEST:commands_model[a_command_that_waits_longer_says_so]
#[test]
fn a_command_that_waits_longer_says_so() {
    let job = |timeout_ms| Command::Exec {
        on: None,
        job: ExecJob {
            argv: vec!["sleep".into(), "1".into()],
            timeout_ms,
            ..ExecJob::default()
        },
    };
    assert_eq!(
        job(None).deadline(),
        Some(EXEC_DEFAULT_TIMEOUT + EXEC_SLACK)
    );
    assert_eq!(
        job(Some(120_000)).deadline(),
        Some(Duration::from_secs(120) + EXEC_SLACK)
    );
    for command in every_command() {
        let expected = match command.name() {
            CommandName::Exec => continue,
            CommandName::MachineAdd | CommandName::MachineConnect => Some(MACHINE_DIAL_TIMEOUT),
            CommandName::Put | CommandName::FileEdit | CommandName::FileWrite => {
                Some(FILE_WRITE_TIMEOUT)
            }
            CommandName::HistoryInfo
            | CommandName::History
            | CommandName::HistoryCopy
            | CommandName::HistorySearch => Some(HISTORY_TIMEOUT),
            _ => None,
        };
        assert_eq!(command.deadline(), expected, "{}", command.name().as_str());
    }
}

/// A put request written by the constructor carries its bytes as base64, which is the JSON form a script writes too.
// TEST:commands_model[a_put_request_carries_its_bytes_as_base64]
#[test]
fn a_put_request_carries_its_bytes_as_base64() {
    let put = Command::put(terminal(), "shot.png", &[0x89, 0x50, 0x4e, 0x47]);
    assert_eq!(
        serde_json::to_value(&put).unwrap(),
        json!({
            "command": "put",
            "terminal": serde_json::to_value(terminal()).unwrap(),
            "name": "shot.png",
            "data_base64": "iVBORw=="
        })
    );
    // The empty file is allowed and has an empty content.
    let empty = Command::put(terminal(), "empty", &[]);
    assert_eq!(serde_json::to_value(&empty).unwrap()["data_base64"], "");
}

/// A file write carries its bytes as base64 and leaves out what was not given; a file is never replaced unless the
/// request says so, also when the JSON leaves the word out.
// TEST:commands_model[a_file_write_request_carries_its_bytes_as_base64]
#[test]
fn a_file_write_request_carries_its_bytes_as_base64() {
    let made = Command::file_write(
        None,
        WriteFile {
            path: "/tmp/out.bin".into(),
            ..WriteFile::default()
        },
        &[0x89, 0x50, 0x4e, 0x47],
    );
    assert_eq!(
        serde_json::to_value(&made).unwrap(),
        json!({
            "command": "file_write",
            "file": {"path": "/tmp/out.bin", "replace": false},
            "data_base64": "iVBORw=="
        })
    );
    // A script that does not say "replace" asks for the safe thing.
    let read: Command = serde_json::from_value(json!({
        "command": "file_write",
        "file": {"path": "/tmp/out.bin"},
        "data_base64": ""
    }))
    .unwrap();
    assert!(matches!(
        &read,
        Command::FileWrite { file, data_base64, .. } if !file.replace && data_base64.is_empty()
    ));
    // The content and the file are both required.
    assert!(
        serde_json::from_value::<Command>(json!({
            "command": "file_write", "file": {"path": "x"}
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<Command>(json!({
            "command": "file_write", "data_base64": ""
        }))
        .is_err()
    );
    // The answer is the saved-file shape under its own name.
    let reply = Reply::FileWrite(FileSaved {
        path: "/tmp/out.bin".into(),
        bytes: 4,
    });
    assert_eq!(reply.name(), CommandName::FileWrite);
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        json!({"command": "file_write", "result": {"path": "/tmp/out.bin", "bytes": 4}})
    );
}

/// A terminal has a JSON form that a script can pass back and a short text form for a command line.
// TEST:commands_model[a_terminal_has_a_text_form_and_a_json_form]
#[test]
fn a_terminal_has_a_text_form_and_a_json_form() {
    let herdr = terminal();
    assert_eq!(herdr.to_string(), "herdr:t1");
    let value = serde_json::to_value(&herdr).unwrap();
    assert_eq!(
        value,
        json!({"herdr": {"machine": {"connection": "c1", "machine": "core-1"}, "native": "t1"}})
    );
    assert_eq!(serde_json::from_value::<Terminal>(value).unwrap(), herdr);
    let rex = Terminal::Rex {
        session: "session:1".into(),
        block: "block:2".into(),
    };
    assert_eq!(rex.to_string(), "rex:session:1/block:2");
    let value = serde_json::to_value(&rex).unwrap();
    assert_eq!(
        value,
        json!({"rex": {"session": "session:1", "block": "block:2"}})
    );
    assert_eq!(serde_json::from_value::<Terminal>(value).unwrap(), rex);
}

/// Start options leave out what is not set, write labels as an object and read an empty object as no options.
// TEST:commands_model[a_start_option_set_round_trips_through_json]
#[test]
fn a_start_option_set_round_trips_through_json() {
    assert_eq!(
        serde_json::to_value(StartOptions::new()).unwrap(),
        json!({"keep": false})
    );
    let mut options = StartOptions::new();
    options.argv = vec!["pi".into()];
    options.cwd = Some("/w".into());
    options.labels = vec![("b".into(), "2".into()), ("a".into(), "1".into())];
    options.keep = true;
    let value = serde_json::to_value(&options).unwrap();
    assert_eq!(
        value,
        json!({"argv": ["pi"], "cwd": "/w", "labels": {"a": "1", "b": "2"}, "keep": true})
    );
    // An object has no order: the labels come back sorted by key.
    let back: StartOptions = serde_json::from_value(value).unwrap();
    options.labels.sort();
    assert_eq!(back, options);
    assert_eq!(
        serde_json::from_value::<StartOptions>(json!({})).unwrap(),
        StartOptions::new()
    );
}

/// An entry shows the address both ways next to what the backend reports.
// TEST:commands_model[a_terminal_entry_round_trips_through_json]
#[test]
fn a_terminal_entry_round_trips_through_json() {
    let entry = TerminalEntry::new(terminal(), pane());
    assert_eq!(entry.text, "herdr:t1");
    let value = serde_json::to_value(&entry).unwrap();
    assert_eq!(value["text"], "herdr:t1");
    assert_eq!(value["address"], serde_json::to_value(terminal()).unwrap());
    assert_eq!(value["pane"]["labels"], json!({"a": "1"}));
    assert_eq!(
        serde_json::from_value::<TerminalEntry>(value).unwrap(),
        entry
    );
}

/// Redacted entries keep no name, folder, label value or real id; the same terminal has the same placeholder in the
/// address, the text and the pane, and a second call numbers them the same way. A Rex address is replaced as well.
// TEST:commands_model[redacting_terminal_entries_hides_the_addresses]
#[test]
fn redacting_terminal_entries_hides_the_addresses() {
    let herdr = TerminalEntry::new(terminal(), pane());
    let mut second_pane = pane();
    second_pane.id = PaneId::new(second_pane.id.0.machine.clone(), "box/t2");
    second_pane.name = Some("deploy".into());
    let rex = TerminalEntry::new(
        Terminal::Rex {
            session: "11111111-aaaa".into(),
            block: "22222222-bbbb".into(),
        },
        second_pane,
    );
    let entries = vec![herdr, rex];
    let redacted = TerminalEntry::redact_all(&entries);
    assert_eq!(redacted.len(), 2);
    let text = serde_json::to_string(&redacted).unwrap();
    for secret in [
        "build",
        "deploy",
        "\"/w\"",
        "core-1",
        "t1",
        "box/t2",
        "11111111-aaaa",
        "22222222-bbbb",
    ] {
        assert!(!text.contains(secret), "{secret} is still there: {text}");
    }
    // The address, its text and the pane id say the same thing.
    let Terminal::Herdr(address) = &redacted[0].address else {
        panic!("a herdr address stays a herdr address");
    };
    assert_eq!(address, &redacted[0].pane.id);
    assert_eq!(redacted[0].text, redacted[0].address.to_string());
    assert!(matches!(redacted[1].address, Terminal::Rex { .. }));
    assert_eq!(redacted[1].text, redacted[1].address.to_string());
    // Placeholders are numbered by first appearance, so the same list always gives the same output.
    assert_eq!(redacted, TerminalEntry::redact_all(&entries));
    // The inputs are untouched.
    assert_eq!(entries[0].pane.name.as_deref(), Some("build"));
}

/// An envelope names the backend and the command, carries `result` for an answer and `error` for a failure, and
/// reads back as the same value. A command with nothing to return has no `result` key.
// TEST:commands_model[an_envelope_round_trips_and_names_its_backend]
#[test]
fn an_envelope_round_trips_and_names_its_backend() {
    let kill = Envelope::new(backend(), CommandName::Kill, Ok(Reply::Kill));
    let value = serde_json::to_value(&kill).unwrap();
    assert_eq!(
        value,
        json!({"schema": ENVELOPE_SCHEMA, "backend": {"kind": "herdr", "version": "9.9.9",
               "transport": "unix-socket"}, "command": "kill", "ok": true})
    );
    assert!(kill.ok());
    assert_eq!(serde_json::from_value::<Envelope>(value).unwrap(), kill);

    let run = Envelope::new(backend(), CommandName::Run, Ok(Reply::Run(terminal())));
    let value = serde_json::to_value(&run).unwrap();
    assert_eq!(value["result"], serde_json::to_value(terminal()).unwrap());
    assert_eq!(serde_json::from_value::<Envelope>(value).unwrap(), run);

    for command in every_command() {
        let envelope = Envelope::new(backend(), command.name(), Ok(reply_to(&command)));
        let text = serde_json::to_string(&envelope).unwrap();
        assert!(!text.contains('\n'), "an envelope is one line");
        assert_eq!(
            serde_json::from_str::<Envelope>(&text).unwrap(),
            envelope,
            "{text}"
        );
    }
}

/// A failed envelope has `ok: false` and the library's own error, and an unknown schema is not read.
// TEST:commands_model[a_failed_envelope_carries_the_error]
#[test]
fn a_failed_envelope_carries_the_error() {
    let error = Error::new(ErrorKind::Unsupported, "Rex has no `label` for terminals");
    let envelope = Envelope::new(backend(), CommandName::Label, Err(error.clone()));
    assert!(!envelope.ok());
    let value = serde_json::to_value(&envelope).unwrap();
    assert_eq!(value["ok"], false);
    assert!(value.get("result").is_none());
    assert_eq!(value["error"]["kind"], "unsupported");
    assert_eq!(
        serde_json::from_value::<Envelope>(value.clone()).unwrap(),
        envelope
    );

    let mut other: Value = value.clone();
    other["schema"] = json!("dogr-shell.cmd/9");
    assert!(serde_json::from_value::<Envelope>(other).is_err());
    let mut no_error = value;
    no_error.as_object_mut().unwrap().remove("error");
    assert!(serde_json::from_value::<Envelope>(no_error).is_err());
}

/// A request to add a machine is a plain object that leaves out what is not set, reads back as the same value, and
/// a script may write only the fields it needs. An empty text is refused before any backend sees it.
// TEST:commands_model[a_machine_add_request_is_plain_and_leaves_out_what_is_not_set]
#[test]
fn a_machine_add_request_is_plain_and_leaves_out_what_is_not_set() {
    let add = Command::MachineAdd {
        add: MachineAdd {
            name: Some("box".into()),
            target: Some("me@box.example.test".into()),
            ..MachineAdd::default()
        },
    };
    let value = serde_json::to_value(&add).unwrap();
    assert_eq!(
        value,
        json!({"command": "machine_add", "add": {"name": "box", "target": "me@box.example.test"}})
    );
    assert_eq!(serde_json::from_value::<Command>(value).unwrap(), add);

    // A Rex request names its addresses; a script can leave out every other field.
    let rex: Command = serde_json::from_value(json!({
        "command": "machine_add",
        "add": {"name": "studio", "endpoints": ["a.example.test", "b.example.test"]}
    }))
    .unwrap();
    let Command::MachineAdd { add } = rex else {
        panic!("not an add")
    };
    assert_eq!(add.endpoints.len(), 2);
    assert!(add.target.is_none() && !add.temporary);

    // A text that is there and empty is a mistake, and the message names the field.
    for (request, field) in [
        (
            MachineAdd {
                name: Some(" ".into()),
                ..MachineAdd::default()
            },
            "name",
        ),
        (
            MachineAdd {
                target: Some(String::new()),
                ..MachineAdd::default()
            },
            "ssh target",
        ),
        (
            MachineAdd {
                endpoints: vec!["a".into(), String::new()],
                ..MachineAdd::default()
            },
            "endpoint",
        ),
    ] {
        let error = request.check_texts().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol);
        assert_eq!(error.action, Some(dogr_shell::ActionRequired::InvalidInput));
        assert!(error.message.contains(field), "{error}");
    }
    assert!(MachineAdd::default().check_texts().is_ok());
}

/// A machine is found by its id before its name; the backend's own host and a text nobody has are refused, each with
/// its own kind of error.
// TEST:commands_model[a_machine_is_found_by_id_then_by_name]
#[test]
fn a_machine_is_found_by_id_then_by_name() {
    let entry = |id: &str, name: &str, origin: Origin| MachineEntry {
        id: id.into(),
        name: name.into(),
        host: None,
        origin,
        route: None,
        endpoints: Vec::new(),
        link: None,
        link_detail: None,
        version: None,
        temporary: false,
    };
    // `b` is the id of the second machine and the name of the third: the id wins.
    let list = [
        entry("core", "home", Origin::Host),
        entry("b", "first", Origin::Proxied),
        entry("c", "b", Origin::Proxied),
    ];
    assert_eq!(find_machine(&list, "b").unwrap().name, "first");
    assert_eq!(find_machine(&list, "first").unwrap().id, "b");

    let unknown = find_machine(&list, "nobody").unwrap_err();
    assert_eq!(unknown.kind, ErrorKind::NotFound);
    assert!(
        unknown.message.contains("machine ls"),
        "the refusal says where to look: {unknown}"
    );
    // The host is found, then refused: it is not an added machine.
    for text in ["core", "home"] {
        assert_eq!(
            find_machine(&list, text).unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }
    let empty = find_machine(&list, "").unwrap_err();
    assert_eq!(empty.action, Some(dogr_shell::ActionRequired::InvalidInput));
}

/// A file edit is one object with the file and its replacements, and an edit that leaves `cwd` out does not write it.
// TEST:commands_model[a_file_edit_request_is_one_object_with_its_replacements]
#[test]
fn a_file_edit_request_is_one_object_with_its_replacements() {
    let edit: Command = serde_json::from_value(json!({
        "command": "file_edit",
        "edit": {"path": "/etc/motd", "edits": [{"old": "a", "new": "b"}]}
    }))
    .unwrap();
    assert_eq!(
        edit,
        Command::FileEdit {
            on: None,
            edit: EditFile {
                path: "/etc/motd".into(),
                cwd: None,
                edits: vec![TextEdit {
                    old: "a".into(),
                    new: "b".into()
                }],
            },
        }
    );
    // Written back, the optional parts are left out.
    assert_eq!(
        serde_json::to_value(&edit).unwrap(),
        json!({
            "command": "file_edit",
            "edit": {"path": "/etc/motd", "edits": [{"old": "a", "new": "b"}]}
        })
    );
    // A replacement without its old text is not a replacement; the list itself is required.
    assert!(
        serde_json::from_value::<Command>(json!({
            "command": "file_edit",
            "edit": {"path": "x", "edits": [{"new": "b"}]}
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<Command>(json!({
            "command": "file_edit", "edit": {"path": "x"}
        }))
        .is_err()
    );
    // The answer is the saved-file shape under its own name.
    let reply = Reply::FileEdit(FileSaved {
        path: "/etc/motd".into(),
        bytes: 3,
    });
    assert_eq!(reply.name(), CommandName::FileEdit);
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        json!({"command": "file_edit", "result": {"path": "/etc/motd", "bytes": 3}})
    );
}

/// The history commands are plain objects: the terminal and the width, then what the call asks for, and a command that
/// reads a page or a search changes nothing.
// TEST:commands_model[a_history_command_is_a_plain_object_and_changes_nothing]
#[test]
fn a_history_command_is_a_plain_object_and_changes_nothing() {
    let term = serde_json::to_value(terminal()).unwrap();
    let info = Command::HistoryInfo {
        terminal: terminal(),
        size: history_size(),
    };
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({"command": "history_info", "terminal": term, "size": {"cols": 80, "rows": 24}})
    );
    // A fetch of the newest rows names nothing but its target; the limit is left out when it is not set.
    let newest = Command::History {
        terminal: terminal(),
        size: history_size(),
        fetch: HistoryFetch::new(HistoryTarget::newest()),
    };
    assert_eq!(
        serde_json::to_value(&newest).unwrap(),
        json!({
            "command": "history", "terminal": term, "size": {"cols": 80, "rows": 24},
            "fetch": {"target": {"tail": {}}}
        })
    );
    let search = Command::HistorySearch {
        terminal: terminal(),
        search: HistorySearch::new("needle"),
    };
    assert_eq!(
        serde_json::to_value(&search).unwrap(),
        json!({"command": "history_search", "terminal": term, "search": {"query": "needle"}})
    );
    // A script may write the short forms too.
    let written: Command = serde_json::from_value(json!({
        "command": "history_search", "terminal": term, "search": {"query": "needle"}
    }))
    .unwrap();
    assert_eq!(written, search);
    // A request with no search text is not a command at all.
    assert!(
        serde_json::from_value::<Command>(
            json!({"command": "history_search", "terminal": term, "search": {}})
        )
        .is_err()
    );
    for name in [
        CommandName::HistoryInfo,
        CommandName::History,
        CommandName::HistoryCopy,
        CommandName::HistorySearch,
    ] {
        assert!(!name.changes(), "{}", name.as_str());
    }
}

/// The copied text is the answer's only field.
// TEST:commands_model[a_history_copy_answer_round_trips_through_json]
#[test]
fn a_history_copy_answer_round_trips_through_json() {
    let reply = Reply::HistoryCopy(HistoryCopied {
        text: "one\ntwo".into(),
    });
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        json!({"command": "history_copy", "result": {"text": "one\ntwo"}})
    );
    assert_eq!(reply.name(), CommandName::HistoryCopy);
}

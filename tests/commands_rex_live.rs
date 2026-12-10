//! Live checks of the terminal commands against a real Rex server.
//!
//! The fake-server tests (`commands_rex.rs`) prove what the library sends; these prove that a real server accepts it
//! and does what the command says. They start a server of their own and are ignored by default:
//!
//! ```text
//! DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" \
//!     cargo test --test commands_rex_live -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Isolation (design section 13): see `tests/rexcommon/isolated.rs`. A scratch folder holds the socket, the state,
//! `HOME`, `ZDOTDIR` and every `XDG_*` folder, and a check at the end that no process of the scratch server is
//! left. No test touches a running Rex.
#![cfg(all(unix, feature = "rex"))]

mod rexcommon;

use std::time::{Duration, Instant};

use dogr_shell::commands::{
    Command, CommandName, Key, LayoutAction, LayoutPlacement, LayoutResult, LayoutSide, MachineAdd,
    ReadKind, ReadScope, Reply, Terminals, WaitReason, WaitSpec,
};
use dogr_shell::live::{Live, StartOptions, Terminal};
use dogr_shell::rex::RexLive;
use dogr_shell::{
    AckMode, ActionRequired, AttachOptions, Attachment, Axis, CallOptions, ConnectionId, ErrorKind,
    LinkState, Origin, Size, StreamItem,
};
use rexcommon::isolated::IsolatedRex;

/// How long a step may take before a test gives up.
const STEP: Duration = Duration::from_secs(25);
/// The size every attach asks for.
const GRID: Size = Size {
    cols: 100,
    rows: 30,
};

/// Calls that give up after one step.
fn call() -> CallOptions {
    CallOptions::with_timeout(STEP)
}

/// What a test reads off an attachment: the output so far.
struct Reader {
    /// The attachment being read.
    attachment: Attachment,
    /// All output bytes received so far.
    output: Vec<u8>,
}

impl Reader {
    /// Attaches to a terminal like the desktop does.
    ///
    /// * `live` - the connection.
    /// * `terminal` - the terminal to watch.
    fn attach(live: &RexLive, terminal: &Terminal) -> Reader {
        let options = AttachOptions {
            ack: AckMode::Explicit,
            ..AttachOptions::default()
        };
        let attachment = live
            .attach(terminal, GRID, &options, call())
            .expect("attach to the terminal");
        Reader {
            attachment,
            output: Vec::new(),
        }
    }

    /// Reads items until the output holds `needle` or the wait ends.
    ///
    /// * `needle` - the text to wait for.
    /// * `wait` - how long to wait.
    ///
    /// Returns whether the text arrived.
    fn wait_for(&mut self, needle: &str, wait: Duration) -> bool {
        let end = Instant::now() + wait;
        while !self.has(needle) {
            if Instant::now() > end {
                return false;
            }
            match self.attachment.recv_timeout(Duration::from_millis(100)) {
                Ok(StreamItem::Output(bytes)) => {
                    self.attachment.handle().acknowledge(bytes.len());
                    self.output.extend_from_slice(&bytes);
                }
                Ok(StreamItem::Ended(reason)) => {
                    panic!("the stream ended while waiting for {needle:?}: {reason:?}")
                }
                Ok(_) | Err(_) => {}
            }
        }
        true
    }

    /// Reads until the output holds `needle`; fails the test when it does not.
    ///
    /// * `needle` - the text to wait for.
    fn until_has(&mut self, needle: &str) {
        assert!(
            self.wait_for(needle, STEP),
            "timed out waiting for {needle:?}; output so far: {:?}",
            self.text()
        );
    }

    /// The output so far as text.
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }

    /// Whether the output holds this text.
    ///
    /// * `needle` - the text to look for.
    fn has(&self, needle: &str) -> bool {
        self.text().contains(needle)
    }
}

/// Starts a scratch shell through the live connection.
///
/// * `live` - the connection.
fn shell(live: &RexLive) -> Terminal {
    match live
        .execute(
            &Command::Run {
                options: StartOptions::new(),
            },
            call(),
        )
        .expect("run")
    {
        Reply::Run(terminal) => terminal,
        other => panic!("run answered {other:?}"),
    }
}

/// The entry of a terminal in `ls`, when it is listed.
///
/// * `live` - the connection.
/// * `terminal` - the terminal to look for.
fn listed(live: &RexLive, terminal: &Terminal) -> Option<dogr_shell::commands::TerminalEntry> {
    live.list(call())
        .expect("ls")
        .into_iter()
        .find(|e| &e.address == terminal)
}

/// Every command a Rex server supports works on a real terminal and does what it says; the five it has no
/// counterpart for say so (label, keep and interrupt; a file read and a document read). The machine list is the
/// server's host list (D35): the server itself, then what `hosts.put` stored.
// TEST:commands_rex_live[every_command_works_on_a_real_server]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn every_command_works_on_a_real_server() {
    let mut rex = IsolatedRex::start();
    {
        let live = RexLive::new(rex.connect("dogr-cmd"), ConnectionId::new("rex-live"));
        for command in [
            CommandName::Label,
            CommandName::Keep,
            CommandName::Interrupt,
            CommandName::FileRead,
            CommandName::DocGet,
            CommandName::DocSet,
            CommandName::Put,
            CommandName::FileEdit,
            CommandName::FileWrite,
        ] {
            assert!(!live.supports(command), "{command}");
        }
        assert!(live.supports(CommandName::MachineLs));
        // A document read, which Rex lacks, is refused by the library on a real server too, and is not a transport
        // failure.
        let doc = Command::DocGet {
            on: None,
            name: "notes".into(),
        };
        let error = live.execute(&doc, call()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{doc:?}");
        // So is a document write: nothing is written and nothing is mistaken for a conflict.
        let write = Command::DocSet {
            on: None,
            name: "notes".into(),
            version: 0,
            value: serde_json::json!(1),
        };
        let error = live.execute(&write, call()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{write:?}");
        // The machine list: the server first and connected; a host stored with `hosts.put` is an address book entry
        // with its address and no link state, and it is gone after `hosts.remove`.
        let machines = |live: &RexLive| match live.execute(&Command::MachineLs, call()).unwrap() {
            Reply::MachineLs(entries) => entries,
            other => panic!("not a machine list: {other:?}"),
        };
        let alone = machines(&live);
        assert_eq!(alone.len(), 1, "{alone:?}");
        assert_eq!(alone[0].origin, Origin::Host);
        assert_eq!(alone[0].link, Some(LinkState::Connected));
        // `machine_add` stores a host by name and addresses; the answer is the stored entry with the id the server made.
        let add = |name: &str, endpoint: &str| Command::MachineAdd {
            add: MachineAdd {
                name: Some(name.into()),
                endpoints: vec![endpoint.into()],
                ..MachineAdd::default()
            },
        };
        let Reply::MachineAdd(stored) = live
            .execute(&add("dgr-made-up", "made-up.example.test"), call())
            .unwrap()
        else {
            panic!("not an add")
        };
        assert!(stored.id.starts_with("host:"), "{stored:?}");
        let listed_hosts = machines(&live);
        assert_eq!(listed_hosts.len(), 2, "{listed_hosts:?}");
        assert_eq!(listed_hosts[1].name, "dgr-made-up");
        assert_eq!(listed_hosts[1].id, stored.id);
        assert_eq!(listed_hosts[1].origin, Origin::AddressBook);
        assert_eq!(listed_hosts[1].link, None);
        assert_eq!(listed_hosts[1].endpoints, ["made-up.example.test"]);
        // The server compares labels ignoring case: a second add must not overwrite the first, and the refusal is a
        // name-taken conflict.
        let taken = live
            .execute(&add("DGR-MADE-UP", "other.example.test"), call())
            .unwrap_err();
        assert_eq!(taken.kind, ErrorKind::Conflict, "{taken}");
        assert_eq!(taken.action, Some(ActionRequired::NameTaken));
        assert_eq!(machines(&live)[1].endpoints, ["made-up.example.test"]);
        // A bad request is refused by the library, and one the library lets through is refused by the server.
        let long = live
            .execute(&add(&"n".repeat(65), "x.example.test"), call())
            .unwrap_err();
        assert_eq!(long.action, Some(ActionRequired::InvalidInput));
        // A rename keeps the id and the addresses (the put replaces the whole host), and a case-only change of its own
        // name is allowed; another host's name, in any case, is a name-taken conflict; the server is not renamable.
        let rename = |machine: &str, name: &str| {
            live.execute(
                &Command::MachineRename {
                    machine: machine.into(),
                    name: name.into(),
                },
                call(),
            )
        };
        let Reply::MachineRename(renamed) = rename("dgr-made-up", "dgr-renamed").unwrap() else {
            panic!("not a rename")
        };
        assert_eq!(
            (renamed.id.as_str(), renamed.name.as_str()),
            (stored.id.as_str(), "dgr-renamed")
        );
        let after = machines(&live);
        assert_eq!(after.len(), 2, "no host was added by the rename: {after:?}");
        assert_eq!(after[1].id, stored.id);
        assert_eq!(after[1].endpoints, ["made-up.example.test"]);
        rename(&stored.id, "DGR-Renamed").expect("a case-only change of its own name");
        live.execute(&add("dgr-second", "second.example.test"), call())
            .unwrap();
        let taken = rename("dgr-second", "dgr-RENAMED").unwrap_err();
        assert_eq!(taken.kind, ErrorKind::Conflict, "{taken}");
        assert_eq!(taken.action, Some(ActionRequired::NameTaken));
        assert_eq!(
            rename(alone[0].id.as_str(), "x").unwrap_err().kind,
            ErrorKind::Unsupported
        );
        assert_eq!(
            rename("dgr-made-up", "again").unwrap_err().kind,
            ErrorKind::NotFound,
            "the old name is gone"
        );
        assert_eq!(machines(&live).len(), 3);
        live.machine_rm("dgr-second", call()).unwrap();
        // The new name works for the removal; the second removal does not find it, and the server itself is not removable.
        assert_eq!(
            live.execute(
                &Command::MachineRm {
                    machine: "DGR-Renamed".into()
                },
                call()
            )
            .unwrap(),
            Reply::MachineRm
        );
        for (text, kind) in [
            ("DGR-Renamed", ErrorKind::NotFound),
            (alone[0].id.as_str(), ErrorKind::Unsupported),
        ] {
            let error = live
                .execute(
                    &Command::MachineRm {
                        machine: text.into(),
                    },
                    call(),
                )
                .unwrap_err();
            assert_eq!(error.kind, kind, "{text}: {error}");
        }
        assert_eq!(machines(&live).len(), 1);

        let terminal = shell(&live);
        let entry = listed(&live, &terminal).expect("ls shows the new terminal");
        assert_eq!(entry.text, terminal.to_string());
        // The text form of an address reads back as the same terminal.
        assert_eq!(live.terminal(&entry.text).unwrap(), terminal);
        let Reply::Get(got) = live
            .execute(
                &Command::Get {
                    terminal: terminal.clone(),
                },
                call(),
            )
            .unwrap()
        else {
            panic!("not an entry")
        };
        assert_eq!(got.address, terminal);

        // Typed text is run: the sum is computed by the shell, so seeing it means the line ran.
        let mut reader = Reader::attach(&live, &terminal);
        live.execute(
            &Command::Send {
                terminal: terminal.clone(),
                text: "echo dogr-$((20+22))-sent".into(),
                submit: true,
            },
            call(),
        )
        .expect("send");
        reader.until_has("dogr-42-sent");

        // The control key that `interrupt` would send, sent by hand: the next line would wait 60 seconds
        // behind `sleep`.
        live.send(&terminal, "sleep 60", true, call())
            .expect("send sleep");
        std::thread::sleep(Duration::from_millis(500));
        live.keys(&terminal, &["ctrl+c".parse::<Key>().unwrap()], call())
            .expect("ctrl+c");
        live.send(&terminal, "echo dogr-$((1+1))-after", true, call())
            .expect("send after");
        reader.until_has("dogr-2-after");

        // `kill` closes the terminal; a session that holds nothing is then removed by `rm`.
        live.execute(
            &Command::Kill {
                terminal: terminal.clone(),
            },
            call(),
        )
        .expect("kill");
        drop(reader);
        let end = Instant::now() + STEP;
        while listed(&live, &terminal).is_some() {
            assert!(Instant::now() < end, "the terminal is still listed");
            std::thread::sleep(Duration::from_millis(200));
        }
        live.execute(
            &Command::Rm {
                terminal: terminal.clone(),
            },
            call(),
        )
        .expect("rm the empty session");
        // A terminal that is gone is an error, not a success.
        let error = live
            .execute(&Command::Kill { terminal }, call())
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");
        live.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// Every change of the arrangement works on a real server: a split starts a terminal in the anchor's session, a swap,
/// a border and a move are accepted, the server's own refusal of a border that is not there comes back unchanged, and
/// a new window holds one more terminal.
// TEST:commands_rex_live[layout_changes_work_on_a_real_server]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn layout_changes_work_on_a_real_server() {
    let mut rex = IsolatedRex::start();
    {
        let live = RexLive::new(rex.connect("dogr-cmd"), ConnectionId::new("rex-live"));
        let layout = |action: LayoutAction| live.layout(&action, call());
        let place = |axis, side, ratio| LayoutPlacement { axis, side, ratio };
        let a = shell(&live);

        // A split beside `a`, and a split of that one below it: the terminals share one session.
        let LayoutResult::Split { terminal: b } = layout(LayoutAction::Split {
            anchor: a.clone(),
            placement: place(Axis::Horizontal, LayoutSide::After, Some(0.3)),
        })
        .expect("split a") else {
            panic!("a split answers a terminal");
        };
        let LayoutResult::Split { terminal: c } = layout(LayoutAction::Split {
            anchor: b.clone(),
            placement: place(Axis::Vertical, LayoutSide::After, None),
        })
        .expect("split b") else {
            panic!("a split answers a terminal");
        };
        let session = |t: &Terminal| match t {
            Terminal::Rex { session, .. } => session.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(session(&a), session(&b));
        assert_eq!(session(&a), session(&c));
        for t in [&a, &b, &c] {
            assert!(listed(&live, t).is_some(), "{t} is listed");
        }

        // The shape is now H(a, V(b, c)). A swap, a border between the halves, and a move.
        assert_eq!(
            layout(LayoutAction::Swap {
                first: a.clone(),
                second: c.clone()
            })
            .expect("swap"),
            LayoutResult::Swap
        );
        assert_eq!(
            layout(LayoutAction::Resize {
                before: c.clone(),
                after: b.clone(),
                axis: Axis::Horizontal,
                ratio: 0.6
            })
            .expect("resize"),
            LayoutResult::Resize
        );
        // The server's own refusal: no vertical border lies between these two.
        let refused = layout(LayoutAction::Resize {
            before: c.clone(),
            after: b.clone(),
            axis: Axis::Vertical,
            ratio: 0.5,
        })
        .unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Protocol, "{refused}");
        assert_eq!(refused.action, Some(ActionRequired::InvalidInput));
        assert_eq!(
            layout(LayoutAction::Move {
                terminal: a.clone(),
                anchor: c.clone(),
                placement: place(Axis::Vertical, LayoutSide::Before, None),
            })
            .expect("move"),
            LayoutResult::Move
        );

        // A new window is one more terminal in the same session.
        let LayoutResult::NewWindow {
            window,
            terminal: d,
        } = layout(LayoutAction::NewWindow {
            terminal: a.clone(),
        })
        .expect("new window")
        else {
            panic!("a new window answers its terminal");
        };
        assert!(!window.is_empty());
        assert_eq!(session(&d), session(&a));
        assert!(listed(&live, &d).is_some());

        // Clean up: end all four, wait until none is listed, then remove the empty session.
        for t in [&a, &b, &c, &d] {
            live.kill(t, call()).expect("kill");
        }
        let end = Instant::now() + STEP;
        while [&a, &b, &c, &d].iter().any(|t| listed(&live, t).is_some()) {
            assert!(Instant::now() < end, "a terminal is still listed");
            std::thread::sleep(Duration::from_millis(200));
        }
        live.rm(&a, call()).expect("rm the empty session");
        live.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// `rm` refuses to end a session while its terminal still runs.
// TEST:commands_rex_live[rm_does_not_end_a_running_terminal]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn rm_does_not_end_a_running_terminal() {
    let mut rex = IsolatedRex::start();
    {
        let live = RexLive::new(rex.connect("dogr-cmd"), ConnectionId::new("rex-live"));
        let terminal = shell(&live);
        let error = live.rm(&terminal, call()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Conflict, "{error}");
        assert!(
            listed(&live, &terminal).is_some(),
            "the terminal survived `rm`"
        );
        live.kill(&terminal, call()).expect("kill");
        live.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// `read` gives the whole scrollback of a real terminal, also when it is larger than one answer of the server
/// (983040 bytes), and refuses a number of lines.
// TEST:commands_rex_live[read_gives_a_scrollback_larger_than_one_answer]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn read_gives_a_scrollback_larger_than_one_answer() {
    let mut rex = IsolatedRex::start();
    {
        let live = RexLive::new(rex.connect("dogr-cmd"), ConnectionId::new("rex-live"));
        let terminal = shell(&live);
        // 30000 numbered lines of 47 characters are about 1.4 MB, so the text needs a second part. The last line is
        // checked, so a read that ran before the output ended is tried again.
        live.send(
            &terminal,
            "seq -f 'dogr-line-%06g-padpadpadpadpadpadpadpadpadpad' 1 30000",
            true,
            call(),
        )
        .expect("send");
        let end = Instant::now() + STEP;
        let read = loop {
            let read = live
                .read(&terminal, ReadScope::Default, call())
                .expect("read");
            if read.text.contains("dogr-line-030000-") {
                break read;
            }
            assert!(Instant::now() < end, "the output never ended");
            std::thread::sleep(Duration::from_millis(300));
        };
        assert_eq!(read.kind, ReadKind::All);
        assert!(read.complete);
        assert!(read.text.len() > 983_040, "{} bytes", read.text.len());
        // Every line is there once and in order: parts that overlapped or lost a piece would break the count.
        let numbers: Vec<u32> = read
            .text
            .lines()
            .filter_map(|l| l.strip_prefix("dogr-line-")?.get(..6)?.parse().ok())
            .collect();
        assert_eq!(numbers, (1..=30_000).collect::<Vec<u32>>());
        // The same answer when the whole scrollback is asked for by name.
        let again = live.read(&terminal, ReadScope::All, call()).expect("read");
        assert_eq!(again.kind, ReadKind::All);

        let error = live
            .read(&terminal, ReadScope::Lines(20), call())
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error}");
        live.kill(&terminal, call()).expect("kill");
        live.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// `wait` on a real server: the limit, a text printed after it began, and the terminal going away when the shell
/// exits (Rex gives no exit code).
// TEST:commands_rex_live[wait_ends_on_a_text_an_exit_and_the_limit]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn wait_ends_on_a_text_an_exit_and_the_limit() {
    let mut rex = IsolatedRex::start();
    {
        let live = RexLive::new(rex.connect("dogr-cmd"), ConnectionId::new("rex-live"));
        let terminal = shell(&live);
        let spec = |output: Option<&str>, timeout_ms| WaitSpec {
            states: vec![],
            output: output.map(str::to_owned),
            timeout_ms,
        };

        let began = Instant::now();
        let quiet = live
            .wait(&terminal, &spec(Some("never-printed"), 1_500), call())
            .expect("wait for the limit");
        assert_eq!(quiet.reason, WaitReason::Timeout);
        assert!(began.elapsed() >= Duration::from_millis(1_400));

        // The text is a sum, so the typed line cannot end the wait by itself.
        live.send(
            &terminal,
            "sleep 1; echo dogr-$((3+4))-printed",
            true,
            call(),
        )
        .expect("send");
        let printed = live
            .wait(&terminal, &spec(Some("dogr-7-printed"), 20_000), call())
            .expect("wait for the text");
        assert_eq!(printed.reason, WaitReason::Output, "{printed:?}");

        live.send(&terminal, "sleep 1; exit", true, call())
            .expect("send exit");
        let ended = live
            .wait(&terminal, &spec(None, 20_000), call())
            .expect("wait for the exit");
        assert_eq!(ended.reason, WaitReason::Exit, "{ended:?}");
        assert_eq!(ended.exit_code, None);
        live.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// What each named key does inside a real terminal: `stty raw -echo; cat -v` prints the bytes it receives in
/// readable form (`^[` is Escape), so the output shows what Rex really sent. The same table is checked on
/// herdr-core in `commands_herdr_live.rs`, so a difference between the two backends shows up as one failing test.
// TEST:commands_rex_live[named_keys_reach_the_program_as_the_bytes_a_terminal_sends]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn named_keys_reach_the_program_as_the_bytes_a_terminal_sends() {
    let mut rex = IsolatedRex::start();
    {
        let live = RexLive::new(rex.connect("dogr-cmd"), ConnectionId::new("rex-live"));
        let terminal = shell(&live);
        let mut reader = Reader::attach(&live, &terminal);
        live.send(
            &terminal,
            "stty raw -echo; echo ready-$((3*3)); cat -v",
            true,
            call(),
        )
        .expect("send cat");
        reader.until_has("ready-9");
        // Every key is followed by a plain `q` so that the pieces can be told apart.
        let mut keys: Vec<Key> = Vec::new();
        let mut want = String::new();
        for (name, expected) in key_table() {
            keys.push(name.parse().unwrap());
            keys.push("q".parse().unwrap());
            want.push_str(expected);
            want.push('q');
        }
        live.keys(&terminal, &keys, call()).expect("keys");
        let arrived = reader.wait_for(&want, Duration::from_secs(8));
        println!("output: {:?}", reader.text());
        assert!(arrived, "expected {want:?} in {:?}", reader.text());
        live.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// The keys the table checks and what `cat -v` prints for each.
fn key_table() -> Vec<(&'static str, &'static str)> {
    vec![
        ("up", "^[[A"),
        ("down", "^[[B"),
        ("right", "^[[C"),
        ("left", "^[[D"),
        ("home", "^[[H"),
        ("end", "^[[F"),
        ("pageup", "^[[5~"),
        ("pagedown", "^[[6~"),
        ("delete", "^[[3~"),
        ("insert", "^[[2~"),
        // `cat -v` leaves a tab as it is.
        ("tab", "\t"),
        ("esc", "^["),
        ("backspace", "^?"),
        ("ctrl+a", "^A"),
        ("ctrl+z", "^Z"),
        ("alt+x", "^[x"),
        ("f1", "^[OP"),
        ("f5", "^[[15~"),
        ("x", "x"),
        ("7", "7"),
    ]
}

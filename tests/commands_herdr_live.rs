//! Live checks of the terminal commands against a real herdr-core.
//!
//! The fake-core tests (`commands_herdr.rs`) prove what the library sends; these prove that a real core accepts it
//! and does what the command says. They start a core of their own and are ignored by default:
//!
//! ```text
//! DOGR_SHELL_HC=$(command -v hc) cargo test --test commands_herdr_live -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Isolation (design section 13): see `tests/common/isolated.rs`. A scratch session, scratch `XDG_*`, `HOME` and
//! `ZDOTDIR`, and a check at the end that no process of the scratch session is left. No test touches a running user
//! session.
#![cfg(all(unix, feature = "herdr"))]

mod common;

use std::time::{Duration, Instant};

use common::isolated::IsolatedCore;
use dogr_shell::commands::{
    Command, ExecJob, Key, MachineAdd, ReadKind, ReadScope, Reply, Terminals, WaitReason, WaitSpec,
};
use dogr_shell::herdr::HerdrLive;
use dogr_shell::live::{Live, Route, StartOptions, Terminal};
use dogr_shell::{
    AckMode, ActionRequired, AttachOptions, Attachment, CallOptions, EditFile, ErrorKind,
    LinkState, Origin, ReadFile, Size, StreamItem, TextEdit, WriteFile,
};

/// How long a step may take before a test gives up.
const STEP: Duration = Duration::from_secs(25);
/// The size every attach asks for.
const GRID: Size = Size {
    cols: 100,
    rows: 30,
};

/// The scratch shell: zsh without the user's setup, or `sh` where there is no zsh.
fn shell_argv() -> Vec<String> {
    if std::path::Path::new("/bin/zsh").exists() {
        vec!["/bin/zsh".into(), "-f".into()]
    } else {
        vec!["/bin/sh".into(), "-i".into()]
    }
}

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
    fn attach(live: &HerdrLive, terminal: &Terminal) -> Reader {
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

    /// Reads items until the output holds `needle`, acknowledging every output item.
    ///
    /// * `needle` - the text to wait for.
    fn until_has(&mut self, needle: &str) {
        let end = Instant::now() + STEP;
        while !self.has(needle) {
            assert!(
                Instant::now() < end,
                "timed out waiting for {needle:?}; output so far: {:?}",
                self.text()
            );
            match self.attachment.recv_timeout(Duration::from_millis(200)) {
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

/// Opens the scratch core as a [`HerdrLive`].
///
/// * `core` - the scratch core.
fn open(core: &IsolatedCore) -> HerdrLive {
    HerdrLive::new(
        core.connect(),
        core.connection_id(),
        Route::UNIX_SOCKET,
        STEP,
    )
    .expect("open the live connection")
}

/// Starts a scratch shell with a label.
///
/// * `live` - the connection.
/// * `keep` - whether the terminal stays listed after it ends.
fn shell(live: &HerdrLive, keep: bool) -> Terminal {
    let mut options = StartOptions::new();
    options.argv = shell_argv();
    options.size = Some(GRID);
    options.labels = vec![("dogr.cmd".into(), "1".into())];
    options.keep = keep;
    match live
        .execute(&Command::Run { options }, call())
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
fn listed(live: &HerdrLive, terminal: &Terminal) -> Option<dogr_shell::commands::TerminalEntry> {
    live.list(call())
        .expect("ls")
        .into_iter()
        .find(|e| &e.address == terminal)
}

/// Every command a real core supports works on a real terminal and does what it says.
// TEST:commands_herdr_live[every_command_works_on_a_real_core]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn every_command_works_on_a_real_core() {
    let core = IsolatedCore::start();
    {
        let live = open(&core);
        // Every command but `layout`: herdr-core keeps its layout in a document, not behind a terminal command (D33).
        for command in dogr_shell::commands::CommandName::ALL {
            let layout = command == dogr_shell::commands::CommandName::Layout;
            assert_eq!(live.supports(command), !layout, "`{command}`");
        }
        let terminal = shell(&live, true);
        let entry = listed(&live, &terminal).expect("ls shows the new terminal");
        assert_eq!(
            entry.pane.labels.get("dogr.cmd").map(String::as_str),
            Some("1")
        );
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

        // Labels: set one, change it, remove it by an empty value.
        let label = |pairs: &[(&str, &str)]| {
            let labels = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            live.execute(
                &Command::Label {
                    terminal: terminal.clone(),
                    labels,
                },
                call(),
            )
            .expect("label");
        };
        label(&[("dogr.extra", "two")]);
        let labels = listed(&live, &terminal).unwrap().pane.labels;
        assert_eq!(labels.get("dogr.extra").map(String::as_str), Some("two"));
        label(&[("dogr.extra", "")]);
        let labels = listed(&live, &terminal).unwrap().pane.labels;
        assert!(!labels.contains_key("dogr.extra"), "{labels:?}");
        live.execute(
            &Command::Keep {
                terminal: terminal.clone(),
                keep: false,
            },
            call(),
        )
        .expect("keep off");
        live.execute(
            &Command::Keep {
                terminal: terminal.clone(),
                keep: true,
            },
            call(),
        )
        .expect("keep on");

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

        // An interrupt stops a running command: the next line would wait 60 seconds behind `sleep`.
        live.execute(
            &Command::Send {
                terminal: terminal.clone(),
                text: "sleep 60".into(),
                submit: true,
            },
            call(),
        )
        .expect("send sleep");
        std::thread::sleep(Duration::from_millis(500));
        live.execute(
            &Command::Interrupt {
                terminal: terminal.clone(),
            },
            call(),
        )
        .expect("interrupt");
        live.execute(
            &Command::Send {
                terminal: terminal.clone(),
                text: "echo dogr-$((1+1))-after".into(),
                submit: true,
            },
            call(),
        )
        .expect("send after");
        reader.until_has("dogr-2-after");

        // `kill` ends the program; the terminal was kept, so `rm` is what removes it.
        live.execute(
            &Command::Kill {
                terminal: terminal.clone(),
            },
            call(),
        )
        .expect("kill");
        drop(reader);
        live.execute(
            &Command::Rm {
                terminal: terminal.clone(),
            },
            call(),
        )
        .expect("rm");
        let end = Instant::now() + STEP;
        while listed(&live, &terminal).is_some() {
            assert!(
                Instant::now() < end,
                "the terminal is still listed after rm"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        // A terminal that is gone is an error, not a success.
        let error = live
            .execute(&Command::Kill { terminal }, call())
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// The three read-only commands of phase 3 work on a real core: the machine list shows the host, a text file is read
/// by lines, a file that is not text or is not there is refused with the right kind, and a document that was never
/// written reads as version 0.
// TEST:commands_herdr_live[machines_files_and_documents_work_on_a_real_core]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn machines_files_and_documents_work_on_a_real_core() {
    let core = IsolatedCore::start();
    {
        let live = open(&core);
        // The core's own host comes first and its link works; no machine was added to the scratch core.
        let machines = live.machines(call()).expect("machine ls");
        assert_eq!(machines.first().map(|m| m.origin), Some(Origin::Host));
        assert!(!machines[0].id.is_empty() && !machines[0].name.is_empty());

        // A text file in the scratch folder, read whole, by lines, and from a folder by a relative path.
        let text: String = (1..=6).map(|n| format!("line {n}\n")).collect();
        let file = core.root.join("lines.txt");
        std::fs::write(&file, &text).unwrap();
        let read = |path: &str, cwd: Option<&str>, offset, limit| {
            live.read_file(
                None,
                &ReadFile {
                    path: path.to_owned(),
                    cwd: cwd.map(str::to_owned),
                    offset,
                    limit,
                },
                call(),
            )
        };
        let whole = read(file.to_str().unwrap(), None, None, None).expect("whole file");
        assert_eq!(
            (whole.text.as_str(), whole.first, whole.last, whole.lines),
            (text.as_str(), 1, 6, 6)
        );
        let middle = read("lines.txt", core.root.to_str(), Some(3), Some(2)).expect("two lines");
        assert_eq!(
            (
                middle.text.as_str(),
                middle.first,
                middle.last,
                middle.lines
            ),
            ("line 3\nline 4\n", 3, 4, 6)
        );
        // The machine's own name or id is accepted by `on`, so a person can type what `machine ls` showed.
        let by_name = live
            .read_file(
                Some(&machines[0].name),
                &ReadFile {
                    path: file.to_str().unwrap().to_owned(),
                    cwd: None,
                    offset: Some(6),
                    limit: None,
                },
                call(),
            )
            .expect("by name");
        assert_eq!(by_name.text, "line 6\n");

        // A file whose bytes are not UTF-8 is not text (a NUL byte alone does not make it so, the core reads it as
        // text), and a file that is not there is not found.
        let binary = core.root.join("blob.bin");
        std::fs::write(&binary, [0u8, 1, 2, 3, 0, 255]).unwrap();
        let error = read(binary.to_str().unwrap(), None, None, None).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol, "{error}");
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{error}");
        let error = read("/nonexistent/dogr-file", None, None, None).unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");
        // A machine that is not in the list is not found either.
        let error = live
            .read_file(
                Some("no-such-machine"),
                &ReadFile {
                    path: file.to_str().unwrap().to_owned(),
                    cwd: None,
                    offset: None,
                    limit: None,
                },
                call(),
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");

        // A document nobody wrote is version 0 with no value, on the host and by the host's own name.
        let never = live
            .document(None, "dogr-never-written", call())
            .expect("doc get");
        assert_eq!(never.version, 0);
        assert!(!never.exists());
        let by_name = live
            .document(Some(&machines[0].name), "dogr-never-written", call())
            .expect("doc get by name");
        assert_eq!(by_name.version, 0);

        // A document is written with the version that was read: the first write names 0, the next names what the
        // last one gave, an old version is a conflict that changes nothing, and what was written reads back.
        let write = |version: u64, value: serde_json::Value| {
            live.document_set(None, "dogr-written", version, &value, call())
        };
        let first = write(0, serde_json::json!({"n": 1})).expect("first write");
        assert_eq!(
            (first.version, first.value),
            (1, serde_json::json!({"n": 1}))
        );
        let second = write(1, serde_json::json!([1, 2])).expect("second write");
        assert_eq!(second.version, 2);
        let stale = write(1, serde_json::json!("late")).unwrap_err();
        assert_eq!(stale.kind, ErrorKind::Conflict, "{stale}");
        let read = live
            .document(None, "dogr-written", call())
            .expect("read back");
        assert_eq!((read.version, read.value), (2, serde_json::json!([1, 2])));
        // By the host's own name it is the same document; a machine nobody has is not found.
        let again = live
            .document_set(
                Some(&machines[0].name),
                "dogr-written",
                2,
                &serde_json::json!(3),
                call(),
            )
            .expect("write by the host's name");
        assert_eq!(again.version, 3);
        let missing = live
            .document_set(
                Some("no-such-machine"),
                "dogr-written",
                0,
                &serde_json::json!(1),
                call(),
            )
            .unwrap_err();
        assert_eq!(missing.kind, ErrorKind::NotFound, "{missing}");

        // The same three through `execute`, as the command line sends them.
        assert!(matches!(
            live.execute(&Command::MachineLs, call()).unwrap(),
            Reply::MachineLs(list) if list.len() == machines.len()
        ));
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// A file is put beside a real terminal: the bytes land on disk exactly as sent (a byte that is not text included), a
/// second file of the same name gets another path, and the folder goes away with the terminal.
// TEST:commands_herdr_live[a_file_is_put_beside_a_real_terminal]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn a_file_is_put_beside_a_real_terminal() {
    let core = IsolatedCore::start();
    {
        let live = open(&core);
        let terminal = shell(&live, false);
        let bytes: Vec<u8> = vec![0, 1, 2, 3, 250, 251, 255, b'\n'];
        let put = |name: &str, bytes: &[u8]| {
            live.put(&terminal, name, bytes, call())
                .expect("put a file")
        };
        let first = put("shot.png", &bytes);
        assert_eq!(first.bytes, bytes.len() as u64);
        assert!(first.path.ends_with("shot.png"), "{}", first.path);
        // The core is on this machine, so the path is a path here.
        assert_eq!(std::fs::read(&first.path).expect("read it back"), bytes);
        // The same name again: the first file stays, the second has a path of its own.
        let second = put("shot.png", b"two");
        assert_ne!(second.path, first.path);
        assert_eq!(std::fs::read(&first.path).unwrap(), bytes);
        assert_eq!(std::fs::read(&second.path).unwrap(), b"two");
        // Through `execute`, as the command line sends it.
        let Reply::Put(third) = live
            .execute(
                &Command::Put {
                    terminal: terminal.clone(),
                    name: "empty".into(),
                    data_base64: String::new(),
                },
                call(),
            )
            .unwrap()
        else {
            panic!("not a saved file")
        };
        assert_eq!(third.bytes, 0);
        assert_eq!(std::fs::read(&third.path).unwrap(), Vec::<u8>::new());
        // A terminal the core does not have is not found, and nothing is written.
        let missing = live.terminal("t404").unwrap();
        let error = live.put(&missing, "x", b"x", call()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");
        // The core removes the folder when it removes the terminal (`rm`, which needs the program to have ended).
        live.execute(
            &Command::Kill {
                terminal: terminal.clone(),
            },
            call(),
        )
        .expect("kill");
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end
            && live
                .execute(
                    &Command::Rm {
                        terminal: terminal.clone(),
                    },
                    call(),
                )
                .is_err()
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        while std::path::Path::new(&first.path).exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            !std::path::Path::new(&first.path).exists(),
            "the file outlived its terminal"
        );
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// A text file is edited on a real core: the exact texts are replaced in one step, the file keeps its mode, a link
/// stays a link, and every refusal (a text not found once, overlapping texts, a file that is not text, a folder, a
/// missing file) leaves the file as it was.
// TEST:commands_herdr_live[a_text_file_is_edited_on_a_real_core]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn a_text_file_is_edited_on_a_real_core() {
    use std::os::unix::fs::PermissionsExt;

    let core = IsolatedCore::start();
    {
        let live = open(&core);
        let dir = core.root.join("edit");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        let text = "alpha\nbeta\ngamma\nh\u{e9}llo\n";
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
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
        let unchanged = |what: &str| {
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "{what}");
        };
        let path = file.to_str().unwrap();

        // Each of these is a conflict, and the file is as it was: all or none.
        for (what, pairs) in [
            ("not found", vec![("nowhere", "x")]),
            ("found twice", vec![("a", "x")]),
            (
                "one good, one missing",
                vec![("beta", "BETA"), ("nowhere", "x")],
            ),
            ("overlap", vec![("alpha\nbe", "x"), ("beta", "y")]),
        ] {
            let error = live
                .edit_file(None, &edit(path, None, &pairs), call())
                .unwrap_err();
            assert_eq!(error.kind, ErrorKind::Conflict, "{what}: {error}");
            assert_eq!(error.backend_kind.as_deref(), Some("edit_failed"), "{what}");
            unchanged(what);
        }

        // Two replacements, one of them a deletion, each found in the file as it was; the multibyte text is kept.
        let saved = live
            .edit_file(
                None,
                &edit(path, None, &[("beta", "BETA"), ("gamma\n", "")]),
                call(),
            )
            .expect("edit the file");
        let after = "alpha\nBETA\nh\u{e9}llo\n";
        assert_eq!(std::fs::read_to_string(&file).unwrap(), after);
        assert_eq!(saved.path, path);
        assert_eq!(saved.bytes, after.len() as u64);
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "the mode changed");

        // A relative path starts at `cwd`, through `execute` as the command line sends it.
        let Reply::FileEdit(relative) = live
            .execute(
                &Command::FileEdit {
                    on: None,
                    edit: edit("notes.txt", dir.to_str(), &[("alpha", "ALPHA")]),
                },
                call(),
            )
            .unwrap()
        else {
            panic!("not a saved file")
        };
        assert_eq!(relative.path, path);
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .starts_with("ALPHA\n")
        );
        // A relative path with no start is refused by the library, before the core could use its own folder.
        let error = live
            .edit_file(None, &edit("notes.txt", None, &[("ALPHA", "x")]), call())
            .unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput));
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .starts_with("ALPHA\n")
        );

        // An edit through a link changes the file the link points to, and the link stays a link.
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        live.edit_file(
            None,
            &edit(link.to_str().unwrap(), None, &[("ALPHA", "Alpha")]),
            call(),
        )
        .expect("edit through a link");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .starts_with("Alpha\n")
        );

        // What is not an editable text file is refused with a word the person can act on.
        let binary = dir.join("binary.bin");
        std::fs::write(&binary, [0xff, 0xfe, 0x00, 0x41]).unwrap();
        let error = live
            .edit_file(
                None,
                &edit(binary.to_str().unwrap(), None, &[("A", "B")]),
                call(),
            )
            .unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{error}");
        assert_eq!(std::fs::read(&binary).unwrap(), [0xff, 0xfe, 0x00, 0x41]);
        let error = live
            .edit_file(
                None,
                &edit(dir.to_str().unwrap(), None, &[("a", "b")]),
                call(),
            )
            .unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{error}");
        let missing = dir.join("missing.txt");
        let error = live
            .edit_file(
                None,
                &edit(missing.to_str().unwrap(), None, &[("a", "b")]),
                call(),
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");
        assert!(!missing.exists(), "an edit made a file");

        // The new content went in through a temporary file that is gone again.
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["binary.bin", "link.txt", "notes.txt"]);
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// A file is written on a real core: bytes of every value arrive unchanged, folders on the way are made, a file that is
/// there (also an empty one, one that is not text, a folder and a link to a file) is a conflict that changes nothing
/// unless the write may replace, a replaced file keeps its mode and a link stays a link, and no temporary file is left.
// TEST:commands_herdr_live[a_file_is_written_on_a_real_core]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn a_file_is_written_on_a_real_core() {
    use std::os::unix::fs::PermissionsExt;

    let core = IsolatedCore::start();
    {
        let live = open(&core);
        let dir = core.root.join("write");
        std::fs::create_dir_all(&dir).unwrap();
        let request = |path: &str, cwd: Option<&str>, replace| WriteFile {
            path: path.into(),
            cwd: cwd.map(str::to_owned),
            replace,
        };
        let every_byte: Vec<u8> = (0..=255u8).collect();

        // A file in folders that are not there yet: the folders are made, and every byte value arrives unchanged.
        let deep = dir.join("one").join("two").join("out.bin");
        let path = deep.to_str().unwrap();
        let saved = live
            .write_file(None, &request(path, None, false), &every_byte, call())
            .expect("write a new file");
        assert_eq!((saved.path.as_str(), saved.bytes), (path, 256));
        assert_eq!(std::fs::read(&deep).unwrap(), every_byte);

        // The same again is a conflict, whatever the content, and the file is as it was.
        let error = live
            .write_file(None, &request(path, None, false), b"other", call())
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Conflict, "{error}");
        assert_eq!(error.action, Some(ActionRequired::FileExists));
        assert_eq!(std::fs::read(&deep).unwrap(), every_byte);

        // Allowed to replace, it takes the place of the file in one step and keeps its mode.
        std::fs::set_permissions(&deep, std::fs::Permissions::from_mode(0o640)).unwrap();
        let saved = live
            .write_file(None, &request(path, None, true), b"second", call())
            .expect("replace the file");
        assert_eq!(saved.bytes, 6);
        assert_eq!(std::fs::read(&deep).unwrap(), b"second");
        let mode = std::fs::metadata(&deep).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "the mode changed");

        // An empty file is a file, and an empty file that is there blocks a create-only write.
        let empty = dir.join("empty");
        live.write_file(
            None,
            &request(empty.to_str().unwrap(), None, false),
            &[],
            call(),
        )
        .expect("write an empty file");
        assert_eq!(std::fs::read(&empty).unwrap(), b"");
        let error = live
            .write_file(
                None,
                &request(empty.to_str().unwrap(), None, false),
                b"x",
                call(),
            )
            .unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::FileExists), "{error}");
        assert_eq!(std::fs::read(&empty).unwrap(), b"");

        // A file that is not text is there as well, and so is a folder.
        let binary = dir.join("binary.bin");
        std::fs::write(&binary, [0xff, 0xfe, 0x00, 0x41]).unwrap();
        let error = live
            .write_file(
                None,
                &request(binary.to_str().unwrap(), None, false),
                b"x",
                call(),
            )
            .unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::FileExists), "{error}");
        assert_eq!(std::fs::read(&binary).unwrap(), [0xff, 0xfe, 0x00, 0x41]);
        let folder = dir.join("one");
        let error = live
            .write_file(
                None,
                &request(folder.to_str().unwrap(), None, false),
                b"x",
                call(),
            )
            .unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::FileExists), "{error}");
        // Allowed to replace, a folder is still not replaced by a file: the core refuses with its own `io` word
        // (nothing a person can fix in the request) and the folder is intact.
        let error = live
            .write_file(
                None,
                &request(folder.to_str().unwrap(), None, true),
                b"x",
                call(),
            )
            .unwrap_err();
        assert_eq!(error.backend_kind.as_deref(), Some("io"), "{error}");
        assert_eq!(error.action, None, "{error}");
        assert!(folder.is_dir() && deep.exists(), "{error}");

        // A link to a file counts as that file, and a write through it changes the target and keeps the link.
        let link = dir.join("link");
        std::os::unix::fs::symlink(&deep, &link).unwrap();
        let error = live
            .write_file(
                None,
                &request(link.to_str().unwrap(), None, false),
                b"x",
                call(),
            )
            .unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::FileExists), "{error}");
        live.write_file(
            None,
            &request(link.to_str().unwrap(), None, true),
            b"through",
            call(),
        )
        .expect("write through a link");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&deep).unwrap(), b"through");

        // A relative path starts at `cwd`, through `execute` as the command line sends it; the answer is absolute.
        let Reply::FileWrite(relative) = live
            .execute(
                &Command::file_write(None, request("rel.bin", dir.to_str(), false), b"rel"),
                call(),
            )
            .unwrap()
        else {
            panic!("not a saved file")
        };
        assert_eq!(relative.path, dir.join("rel.bin").to_str().unwrap());
        assert_eq!(std::fs::read(dir.join("rel.bin")).unwrap(), b"rel");
        // With no start, the library refuses before the core could use its own folder.
        let error = live
            .write_file(None, &request("nostart.bin", None, false), b"x", call())
            .unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput));
        assert!(!dir.join("nostart.bin").exists());

        // A path below a file cannot be made (the question about it ends in the core's `io` word, and nothing is
        // written), and a machine nobody has is not found.
        let below = deep.join("below.txt");
        let error = live
            .write_file(
                None,
                &request(below.to_str().unwrap(), None, false),
                b"x",
                call(),
            )
            .unwrap_err();
        assert_eq!(error.backend_kind.as_deref(), Some("io"), "{error}");
        assert!(!below.exists(), "{error}");
        let stranger = dir.join("stranger.bin");
        let error = live
            .write_file(
                Some("no-such-machine"),
                &request(stranger.to_str().unwrap(), None, true),
                b"x",
                call(),
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");
        assert!(!stranger.exists());

        // More than one call may carry is refused before anything is sent.
        let too_big = vec![0u8; (8 << 20) + 1];
        let error = live
            .write_file(
                None,
                &request(stranger.to_str().unwrap(), None, true),
                &too_big,
                call(),
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::LimitExceeded);
        assert!(!stranger.exists());

        // The new content went in through temporary files that are gone again.
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .chain(std::fs::read_dir(dir.join("one").join("two")).unwrap())
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["binary.bin", "empty", "link", "one", "out.bin", "rel.bin"]
        );
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// A program is run on a real core: its output, folder, variables and input arrive as sent, a failing program is an
/// answer with its code and its error text, bytes that are not text are kept, a program that runs past its limit is
/// ended and says so, and a program the machine cannot start and a machine nobody has are refused by the core.
// TEST:commands_herdr_live[a_program_is_run_on_a_real_core]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn a_program_is_run_on_a_real_core() {
    let core = IsolatedCore::start();
    {
        let live = open(&core);
        let machines = live.machines(call()).expect("machine ls");
        // The command's own deadline, as the command line uses it, so a program may run as long as it asked.
        let exec = |on: Option<&str>, job: ExecJob| {
            let command = Command::Exec {
                on: on.map(str::to_owned),
                job,
            };
            let options = command
                .deadline()
                .map_or_else(call, CallOptions::with_timeout);
            live.execute(&command, options).map(|reply| match reply {
                Reply::Exec(outcome) => outcome,
                other => panic!("not an exec: {other:?}"),
            })
        };
        let argv = |items: &[&str]| ExecJob {
            argv: items.iter().map(|s| (*s).to_owned()).collect(),
            ..ExecJob::default()
        };
        let line = |text: &str| ExecJob {
            line: Some(text.to_owned()),
            ..ExecJob::default()
        };

        // A plain program, on the host and by the host's own name.
        let hi = exec(None, argv(&["echo", "hi"])).expect("echo");
        assert_eq!((hi.stdout.as_str(), hi.code), ("hi\n", Some(0)));
        assert!(hi.success() && !hi.truncated && !hi.timed_out);
        let by_name = exec(Some(&machines[0].name), argv(&["echo", "named"])).expect("by name");
        assert_eq!(by_name.stdout, "named\n");

        // The folder and the variables reach a shell line, which can use a pipe and a variable.
        let mut job = line("echo \"$DOGR_A/$DOGR_B\"; pwd -P");
        job.cwd = Some(core.root.to_str().unwrap().to_owned());
        job.env.insert("DOGR_A".into(), "one".into());
        job.env.insert("DOGR_B".into(), String::new());
        let shell = exec(None, job).expect("line");
        let folder = std::fs::canonicalize(&core.root).unwrap();
        assert_eq!(
            shell.stdout,
            format!("one/\n{}\n", folder.display()),
            "{shell:?}"
        );

        // The input is the program's standard input and is closed after it, so `cat` ends.
        let mut job = argv(&["cat"]);
        job.set_input(b"hello\n\0world");
        let echoed = exec(None, job).expect("cat");
        assert_eq!(echoed.stdout_bytes().unwrap(), b"hello\n\0world");

        // A program that fails is an answer: its code and its error text, not an error of the command.
        let failed = exec(None, line("echo oops >&2; exit 3")).expect("failing program");
        assert_eq!((failed.code, failed.stderr.as_str()), (Some(3), "oops\n"));
        assert!(!failed.success() && failed.stdout.is_empty());

        // Bytes that are not text: the text has the replacement character, the exact bytes are beside it.
        let raw = exec(None, argv(&["printf", "\\377"])).expect("printf");
        assert_eq!(raw.stdout_bytes().unwrap(), vec![0xff]);
        assert_eq!(raw.stdout_base64.as_deref(), Some("/w=="));

        // A program that runs past its limit is ended, and the answer says so well before the program would end.
        let started = Instant::now();
        let mut job = argv(&["sleep", "20"]);
        job.timeout_ms = Some(500);
        let slow = exec(None, job).expect("timeout");
        assert!(slow.timed_out && !slow.success(), "{slow:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{slow:?}");

        // A program the machine cannot start is the core's refusal, in its own words (it never ran, so there is no
        // code); and a machine nobody has is not found.
        let missing = exec(None, argv(&["dogr-no-such-program"])).unwrap_err();
        assert_eq!(
            missing.backend_kind.as_deref(),
            Some("spawn_failed"),
            "{missing}"
        );
        assert!(
            missing.message.contains("dogr-no-such-program"),
            "{missing}"
        );
        let error = exec(Some("no-such-machine"), argv(&["true"])).unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// A machine is added, connected, renamed and removed on a real core by the commands, by the name that `machine ls` shows. The
/// "other machine" is a second scratch session reached through `sh -c` (`via`), so no network and no real computer
/// are touched; the core's own host is refused for the removal and the connection.
// TEST:commands_herdr_live[a_machine_is_added_connected_and_removed_on_a_real_core]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn a_machine_is_added_connected_and_removed_on_a_real_core() {
    let core = IsolatedCore::start();
    let other = format!("other-{}", std::process::id());
    core.adopt_peer(&other);
    {
        let live = open(&core);
        let host = live.machines(call()).expect("machine ls")[0].clone();
        let add = Command::MachineAdd {
            add: MachineAdd {
                name: Some("loop".into()),
                via: Some("sh -c".into()),
                session: Some(other.clone()),
                ..MachineAdd::default()
            },
        };
        let Reply::MachineAdd(added) = live.execute(&add, call()).expect("machine add") else {
            panic!("not an add")
        };
        assert_eq!(added.name, "loop");
        assert_eq!(added.origin, Origin::Proxied);

        // The new machine is in the list, found by its name and by its id, and connects.
        let list = live.machines(call()).unwrap();
        assert_eq!(list.len(), 2, "{list:?}");
        for text in ["loop", added.id.as_str()] {
            let Reply::MachineConnect(machine) = live
                .execute(
                    &Command::MachineConnect {
                        machine: text.into(),
                    },
                    call(),
                )
                .unwrap_or_else(|e| panic!("connect {text}: {e}"))
            else {
                panic!("not a connect")
            };
            assert_eq!(machine.link, Some(LinkState::Connected), "{machine:?}");
        }

        // The same name twice is refused with words a person can act on; the host cannot be removed or connected.
        let again = live.execute(&add, call()).unwrap_err();
        assert!(
            matches!(
                again.action,
                Some(ActionRequired::NameTaken | ActionRequired::AlreadyAdded)
            ),
            "{again:?}"
        );
        for command in [
            Command::MachineRm {
                machine: host.name.clone(),
            },
            Command::MachineConnect {
                machine: host.id.clone(),
            },
        ] {
            assert_eq!(
                live.execute(&command, call()).unwrap_err().kind,
                ErrorKind::Unsupported,
                "{command:?}"
            );
        }

        // A rename by the name and then by the id: the machine keeps its id and its link, the old name is gone, and
        // the core's own host cannot be renamed.
        for (text, name) in [("loop", "loop2"), (added.id.as_str(), "loop3")] {
            let Reply::MachineRename(renamed) = live
                .execute(
                    &Command::MachineRename {
                        machine: text.into(),
                        name: name.into(),
                    },
                    call(),
                )
                .unwrap_or_else(|e| panic!("rename {text}: {e}"))
            else {
                panic!("not a rename")
            };
            assert_eq!(
                (renamed.id.as_str(), renamed.name.as_str()),
                (added.id.as_str(), name)
            );
            let names: Vec<String> = live
                .machines(call())
                .unwrap()
                .into_iter()
                .map(|m| m.name)
                .collect();
            assert!(names.iter().any(|n| n == name), "{names:?}");
            assert!(!names.iter().any(|n| n == "loop"), "{names:?}");
        }
        assert_eq!(
            live.machine_rename(&host.name, "x", call())
                .unwrap_err()
                .kind,
            ErrorKind::Unsupported
        );
        let old = live
            .machine_rename("loop", "again", call())
            .expect_err("the old name is gone");
        assert_eq!(old.kind, ErrorKind::NotFound);

        assert_eq!(
            live.execute(
                &Command::MachineRm {
                    machine: "loop3".into()
                },
                call()
            )
            .unwrap(),
            Reply::MachineRm
        );
        assert_eq!(live.machines(call()).unwrap().len(), 1);
        let gone = live
            .machine_rm("loop3", call())
            .expect_err("it was removed already");
        assert_eq!(gone.kind, ErrorKind::NotFound);
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// Reads a terminal until the text holds a marker.
///
/// * `live` - the connection.
/// * `terminal` - the terminal to read.
/// * `scope` - how much to read.
/// * `needle` - the text to wait for.
///
/// Returns the answer that held the marker; panics when none does within a step.
fn read_until(
    live: &HerdrLive,
    terminal: &Terminal,
    scope: ReadScope,
    needle: &str,
) -> dogr_shell::commands::ReadOutput {
    let end = Instant::now() + STEP;
    loop {
        let out = live.read(terminal, scope, call()).expect("read");
        if out.text.contains(needle) {
            return out;
        }
        assert!(
            Instant::now() < end,
            "`{needle}` never showed in {:?}",
            out.text
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `read` shows the screen by default and history above it when asked; the whole scrollback is refused, and a
/// terminal that was killed can still be read.
// TEST:commands_herdr_live[read_shows_the_screen_and_the_history_above_it]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn read_shows_the_screen_and_the_history_above_it() {
    let core = IsolatedCore::start();
    {
        let live = open(&core);
        let terminal = shell(&live, true);
        // The markers are sums, so seeing them means the shell computed them and not that the typed line is shown.
        live.send(
            &terminal,
            "echo dogr-$((1+1))-first; seq 1 150; echo dogr-$((2+2))-last",
            true,
            call(),
        )
        .expect("send");
        let screen = read_until(&live, &terminal, ReadScope::Default, "dogr-4-last");
        assert_eq!(screen.kind, ReadKind::Screen);
        assert!(
            !screen.text.contains("dogr-2-first"),
            "150 lines do not fit a screen of {} rows",
            GRID.rows
        );
        let history = read_until(&live, &terminal, ReadScope::Lines(500), "dogr-2-first");
        assert_eq!(history.kind, ReadKind::History);
        assert!(history.text.contains("dogr-4-last"));
        assert!(history.text.len() > screen.text.len());

        let error = live.read(&terminal, ReadScope::All, call()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error}");

        live.kill(&terminal, call()).expect("kill");
        let after = live.read(&terminal, ReadScope::Default, call());
        assert!(
            after.is_ok(),
            "a killed terminal is still readable: {after:?}"
        );
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// `wait` on a real core: a text printed after it began, the program's ending with its exit code, and the limit.
// TEST:commands_herdr_live[wait_ends_on_a_text_an_exit_and_the_limit]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn wait_ends_on_a_text_an_exit_and_the_limit() {
    let core = IsolatedCore::start();
    {
        let live = open(&core);
        let terminal = shell(&live, true);
        let spec = |output: Option<&str>, timeout_ms| WaitSpec {
            states: vec![],
            output: output.map(str::to_owned),
            timeout_ms,
        };

        // The limit comes first, as an answer: nothing is printed for a second and a half.
        let began = Instant::now();
        let quiet = live
            .wait(&terminal, &spec(Some("never-printed"), 1_500), call())
            .expect("wait for the limit");
        assert_eq!(quiet.reason, WaitReason::Timeout);
        assert!(began.elapsed() >= Duration::from_millis(1_400));

        // The text is a sum, so the typed line (which holds the sum, not the result) cannot end the wait by itself.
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

        // The program's ending, with the exit code the core knows.
        live.send(&terminal, "sleep 1; exit 7", true, call())
            .expect("send exit");
        let ended = live
            .wait(&terminal, &spec(None, 20_000), call())
            .expect("wait for the exit");
        assert_eq!(ended.reason, WaitReason::Exit, "{ended:?}");
        assert_eq!(ended.exit_code, Some(7), "{ended:?}");
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// What each named key does inside a real terminal: `stty raw -echo; cat -v` prints the bytes it receives in
/// readable form (`^[` is Escape), so the output shows what the core really sent.
// TEST:commands_herdr_live[named_keys_reach_the_program_as_the_bytes_a_terminal_sends]
#[test]
#[ignore = "needs herdr-core: set DOGR_SHELL_HC"]
fn named_keys_reach_the_program_as_the_bytes_a_terminal_sends() {
    let core = IsolatedCore::start();
    {
        let live = open(&core);
        let terminal = shell(&live, false);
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
        let table = key_table();
        let mut keys: Vec<Key> = Vec::new();
        let mut want = String::new();
        for (name, expected) in &table {
            keys.push(name.parse().unwrap());
            keys.push("q".parse().unwrap());
            want.push_str(expected);
            want.push('q');
        }
        live.keys(&terminal, &keys, call()).expect("keys");
        let arrived = wait_for(&mut reader, &want);
        println!("output: {:?}", reader.text());
        assert!(arrived, "expected {want:?} in {:?}", reader.text());
        live.close();
    }
    assert_eq!(core.shutdown(), Vec::<u32>::new(), "processes left behind");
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

/// Reads until the output holds `needle`, without failing the test: whether it appeared is returned.
///
/// * `reader` - the reader.
/// * `needle` - the text to wait for.
fn wait_for(reader: &mut Reader, needle: &str) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while !reader.has(needle) {
        if Instant::now() > end {
            return false;
        }
        if let Ok(StreamItem::Output(bytes)) =
            reader.attachment.recv_timeout(Duration::from_millis(100))
        {
            reader.attachment.handle().acknowledge(bytes.len());
            reader.output.extend_from_slice(&bytes);
        }
    }
    true
}

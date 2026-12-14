//! Runs the terminal commands of the real `dgrs` binary against scratch backends it did not start itself (design D30
//! and section 13).
//!
//! The tests are ignored by default because they need the programs of real backends. Run them with:
//!
//! ```text
//! DOGR_SHELL_HC=/path/to/hc DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" \
//!     cargo test -p dogr-shell-cli --test live_terminals -- --ignored --test-threads=1
//! ```
//!
//! Each test starts its own instance through `dogr_shell_cli::instance::Scratch` and a configuration folder of its own,
//! and checks at the end that nothing is left behind. Nothing here touches a running herdr-core or Rex.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;

use dogr_shell_cli::instance::{HC_VARIABLE, REX_VARIABLE, Scratch, resolve_program};
use dogr_shell_cli::source::{RexAddress, Source};

/// A program that stays when it is told to stop (it ignores the stop key and waits).
const STAYS: &str = "trap '' INT; while :; do sleep 1; done";

/// The arguments that start one terminal on a backend: a program on herdr-core, the machine's own shell on Rex.
fn start_args(kind: &str) -> Vec<&'static str> {
    if kind == "herdr" {
        vec!["run", "--", "sh", "-c", STAYS]
    } else {
        vec!["run"]
    }
}

/// A scratch backend and the way to talk to it through the tool.
struct Rig {
    /// The instance.
    scratch: Scratch,
    /// The configuration folder of the person who types the commands.
    config: PathBuf,
}

/// What one command answered.
struct Answer {
    /// The exit status.
    code: i32,
    /// The envelope printed on standard output, when there was one.
    envelope: Option<serde_json::Value>,
    /// Standard error.
    stderr: String,
}

impl Rig {
    /// Starts a scratch backend and an empty configuration folder.
    ///
    /// * `kind` - `herdr` or `rex`.
    /// * `name` - a name for the configuration folder.
    fn start(kind: &str, name: &str) -> Rig {
        let scratch = if kind == "herdr" {
            let hc = resolve_program(None, HC_VARIABLE, "hc").unwrap();
            Scratch::start_herdr(&hc).expect("start the scratch core")
        } else {
            let rex = resolve_program(None, REX_VARIABLE, "rex").unwrap();
            Scratch::start_rex(&rex).expect("start the scratch Rex")
        };
        let config = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("live-terminals-{name}"));
        let _ = std::fs::remove_dir_all(&config);
        std::fs::create_dir_all(&config).unwrap();
        Rig { scratch, config }
    }

    /// The path of the instance's socket.
    fn path(&self) -> String {
        match self.scratch.source() {
            Source::Socket(path) | Source::Rex(RexAddress::Unix(path)) => {
                path.to_string_lossy().into_owned()
            }
            other => panic!("not a socket source: {other:?}"),
        }
    }

    /// The flag that names the instance: `--herdr` for a core (its socket goes in `HC_SOCKET`, see
    /// [`Rig::hc_socket`]), `--rex=PATH` for a Rex server.
    fn flag(&self) -> String {
        match self.scratch.source() {
            Source::Socket(_) => "--herdr".to_owned(),
            _ => format!("--rex={}", self.path()),
        }
    }

    /// The value of `HC_SOCKET` for a run on this instance: the scratch core's exact socket (a core at an unusual path
    /// is reached the way `hc` reaches it). Rex has none.
    fn hc_socket(&self) -> Option<String> {
        match self.scratch.source() {
            Source::Socket(_) => Some(self.path()),
            _ => None,
        }
    }

    /// Runs the tool with arguments and the instance named by flag.
    ///
    /// * `config` - the configuration folder.
    /// * `backend` - the environment variable DGRS_BACKEND, if any.
    /// * `args` - the arguments.
    /// * `flagged` - whether to add the flag that names the instance.
    fn go(&self, config: &Path, backend: Option<&str>, args: &[&str], flagged: bool) -> Answer {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dgrs"));
        // The flag goes first: after `--` everything is the program that `run` starts. The whole line goes behind
        // `shell`, except a command of the tool's own such as `use`.
        let mut line: Vec<&str> = Vec::new();
        let flag = self.flag();
        if flagged {
            line.push(flag.as_str());
        }
        line.extend(args);
        command
            .args(common::behind_shell(&line))
            .env("DGRS_CONFIG_DIR", config)
            // The tool must not depend on the caller's environment.
            .env_remove("HC_SESSION")
            .env_remove("HC_SOCKET")
            .env_remove("DGRS_BACKEND");
        // A saved herdr-core connection finds the scratch core through the same variable, so it is set on every run.
        if let Some(socket) = self.hc_socket() {
            command.env("HC_SOCKET", socket);
        }
        if let Some(name) = backend {
            command.env("DGRS_BACKEND", name);
        }
        answer(command.output().expect("the tool starts"))
    }

    /// Runs a command on the instance, named by flag, with the person's own configuration folder.
    fn cmd(&self, args: &[&str]) -> Answer {
        self.go(&self.config, None, args, true)
    }

    /// Runs a command on the instance with bytes on its standard input.
    ///
    /// * `args` - the arguments.
    /// * `input` - what the tool reads from its standard input.
    fn cmd_with_input(&self, args: &[&str], input: &[u8]) -> Answer {
        use std::io::Write;
        use std::process::Stdio;
        let flag = self.flag();
        let mut line = vec![flag.as_str()];
        line.extend(args);
        let mut command = Command::new(env!("CARGO_BIN_EXE_dgrs"));
        command
            .args(common::behind_shell(&line))
            .env("DGRS_CONFIG_DIR", &self.config)
            .env_remove("HC_SESSION")
            .env_remove("HC_SOCKET")
            .env_remove("DGRS_BACKEND")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(socket) = self.hc_socket() {
            command.env("HC_SOCKET", socket);
        }
        let mut child = command.spawn().expect("the tool starts");
        // The input is small, so it fits the pipe and no thread is needed.
        child.stdin.take().unwrap().write_all(input).unwrap();
        answer(child.wait_with_output().expect("the tool ends"))
    }
}

/// Reads what a run printed.
fn answer(output: Output) -> Answer {
    let text = String::from_utf8(output.stdout).unwrap();
    let envelope = text
        .lines()
        .next()
        .and_then(|line| serde_json::from_str(line).ok());
    Answer {
        code: output.status.code().unwrap_or(-1),
        envelope,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

impl Answer {
    /// The envelope of a command that worked, checked for its shape.
    ///
    /// * `kind` - the backend the envelope must name.
    /// * `command` - the command it must name.
    fn ok(&self, kind: &str, command: &str) -> &serde_json::Value {
        assert_eq!(self.code, 0, "{command}: {}", self.stderr);
        let envelope = self.envelope.as_ref().expect("an envelope");
        assert_eq!(envelope["schema"], "dogr-shell.cmd/1", "{envelope}");
        assert_eq!(envelope["backend"]["kind"], kind, "{envelope}");
        assert_eq!(envelope["command"], command, "{envelope}");
        assert_eq!(envelope["ok"], true, "{envelope}");
        envelope
    }

    /// The envelope of a command that failed: the status and the error kind it must carry.
    fn failed(&self, code: i32, kind: &str) -> &serde_json::Value {
        assert_eq!(self.code, code, "stderr: {}", self.stderr);
        let envelope = self.envelope.as_ref().expect("an envelope");
        assert_eq!(envelope["ok"], false, "{envelope}");
        assert_eq!(envelope["error"]["kind"], kind, "{envelope}");
        envelope
    }
}

/// The address of the first terminal that was not there before, from the list of `ls`.
fn addresses(answer: &Answer, kind: &str) -> Vec<String> {
    answer.ok(kind, "ls")["result"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|entry| entry["text"].as_str().expect("the address text").to_owned())
        .collect()
}

/// Walks every terminal command through the binary on one backend.
///
/// * `kind` - `herdr` or `rex`.
/// * `name` - a name for the configuration folder.
// TEST:live_terminals[every_command_runs_through_the_tool_on_both_backends]
fn walk(kind: &str, name: &str) {
    let mut rig = Rig::start(kind, name);
    let labels = kind == "herdr";

    // `info` lists the commands the connection supports; Rex has no labels, no keep and no interrupt.
    let info = rig.cmd(&["info"]);
    assert_eq!(info.code, 0, "{}", info.stderr);
    let info = info.envelope.expect("info JSON");
    let commands: Vec<&str> = info["commands"]
        .as_array()
        .expect("commands")
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert!(commands.contains(&"ls") && commands.contains(&"run") && commands.contains(&"kill"));
    assert_eq!(commands.contains(&"label"), labels, "{commands:?}");
    assert_eq!(commands.contains(&"interrupt"), labels, "{commands:?}");
    // Only Rex edits its layout through commands.
    assert_eq!(commands.contains(&"layout"), !labels, "{commands:?}");
    // Both have a machine list (herdr-core's machines, Rex's host list); only herdr-core has file reads, documents and
    // programs run beside its terminals.
    assert!(commands.contains(&"machine_ls"), "{commands:?}");
    for name in [
        "file_read",
        "doc_get",
        "doc_set",
        "exec",
        "put",
        "file_edit",
        "file_write",
    ] {
        assert_eq!(commands.contains(&name), labels, "{name}: {commands:?}");
    }

    // Start a terminal: the answer carries its address in the text form every other command accepts.
    let before = addresses(&rig.cmd(&["ls"]), kind);
    // Rex starts only its own shell: a program is a command the backend cannot do (status 3). The program below
    // ignores the stop key, so `keys ctrl+c` does not end the terminal under the test.
    if labels {
        rig.cmd(&["run", "--label", "case=walk", "--", "sh", "-c", STAYS])
            .ok(kind, "run");
    } else {
        rig.cmd(&["run", "--", "sh", "-c", STAYS])
            .failed(3, "unsupported");
        rig.cmd(&["run"]).ok(kind, "run");
    }
    let after = addresses(&rig.cmd(&["ls"]), kind);
    let made: Vec<&String> = after.iter().filter(|a| !before.contains(a)).collect();
    assert_eq!(made.len(), 1, "one new terminal: {before:?} -> {after:?}");
    let address = made[0].clone();

    // `get` shows it; on herdr-core the label that marks it as ours is there.
    let got = rig.cmd(&["get", &address]);
    let entry = &got.ok(kind, "get")["result"];
    assert_eq!(entry["text"], address.as_str());
    if labels {
        assert_eq!(entry["pane"]["labels"]["dgr.made"], "1", "{entry}");
        assert_eq!(entry["pane"]["labels"]["case"], "walk", "{entry}");
    }

    // A person who never made this terminal (a configuration folder of its own) is refused, and `--force` allows it.
    let stranger = rig.config.join("stranger");
    std::fs::create_dir_all(&stranger).unwrap();
    let refused = rig.go(&stranger, None, &["send", &address, "echo no"], true);
    assert_eq!(refused.code, 2, "{}", refused.stderr);
    assert!(refused.stderr.contains("--force"), "{}", refused.stderr);
    assert!(refused.envelope.is_some(), "the refusal has an envelope");
    rig.go(
        &stranger,
        None,
        &["send", &address, "echo forced", "--force"],
        true,
    )
    .ok(kind, "send");

    // The ordinary commands.
    rig.cmd(&["send", &address, "echo hello"]).ok(kind, "send");
    // `read` shows what the terminal shows: the typed line is echoed on both backends. Herdr-core gives the screen,
    // Rex the whole scrollback, and each refuses the other's way (status 3).
    let end = std::time::Instant::now() + std::time::Duration::from_secs(25);
    let read = loop {
        let read = rig.cmd(&["read", &address]);
        let result = read.ok(kind, "read")["result"].clone();
        if result["text"]
            .as_str()
            .is_some_and(|t| t.contains("echo hello"))
        {
            break result;
        }
        assert!(std::time::Instant::now() < end, "never showed: {result}");
        std::thread::sleep(std::time::Duration::from_millis(300));
    };
    assert_eq!(read["kind"], if labels { "screen" } else { "all" });
    assert_eq!(read["complete"], true);
    if labels {
        rig.cmd(&["read", &address, "--lines", "20"])
            .ok(kind, "read");
        rig.cmd(&["read", &address, "--all"])
            .failed(3, "unsupported");
    } else {
        rig.cmd(&["read", &address, "--all"]).ok(kind, "read");
        rig.cmd(&["read", &address, "--lines", "20"])
            .failed(3, "unsupported");
    }
    // `wait`: a text printed after it began ends it, and a limit is an answer with its own status, 4, and a normal
    // envelope. The wait starts first and the text is typed while it runs: on herdr-core the terminal's program is a
    // loop that never reads, so the echo of the typed line is the text that appears (the same on Rex's shell).
    let printed = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            rig.cmd(&[
                "wait",
                &address,
                "--output",
                "dogr-after-wait",
                "--timeout",
                "20",
            ])
        });
        std::thread::sleep(std::time::Duration::from_secs(2));
        rig.cmd(&["send", &address, "dogr-after-wait"])
            .ok(kind, "send");
        waiting.join().expect("the waiting command ends")
    });
    assert_eq!(
        printed.ok(kind, "wait")["result"]["reason"],
        "output",
        "{:?}",
        printed.envelope
    );
    let quiet = rig.cmd(&[
        "wait",
        &address,
        "--output",
        "never-printed",
        "--timeout",
        "1.5",
    ]);
    assert_eq!(quiet.code, 4, "{}", quiet.stderr);
    let envelope = quiet.envelope.as_ref().expect("a timeout has an envelope");
    assert_eq!(envelope["ok"], true, "{envelope}");
    assert_eq!(envelope["result"]["reason"], "timeout", "{envelope}");
    // A limit that makes no sense is the person's to change: status 2, nothing waited.
    assert_eq!(rig.cmd(&["wait", &address, "--timeout", "0"]).code, 2);
    rig.cmd(&["keys", &address, "ctrl+c"]).ok(kind, "keys");
    if labels {
        rig.cmd(&["label", &address, "extra=1", "case="])
            .ok(kind, "label");
        let relabelled = rig.cmd(&["get", &address]);
        let entry = &relabelled.ok(kind, "get")["result"];
        assert_eq!(entry["pane"]["labels"]["extra"], "1", "{entry}");
        assert!(entry["pane"]["labels"].get("case").is_none(), "{entry}");
        rig.cmd(&["keep", &address]).ok(kind, "keep");
        rig.cmd(&["keep", &address, "--off"]).ok(kind, "keep");
        rig.cmd(&["interrupt", &address]).ok(kind, "interrupt");
    } else {
        // A command the backend cannot do: status 3, and the envelope says `unsupported`.
        rig.cmd(&["label", &address, "a=b"])
            .failed(3, "unsupported");
        rig.cmd(&["keep", &address]).failed(3, "unsupported");
        rig.cmd(&["interrupt", &address]).failed(3, "unsupported");
    }

    // `machine ls`, `file read` and `doc get` only read, so any person may send them, with no terminal of theirs.
    // herdr-core answers all three; Rex answers `machine ls` with its host list (the server first) and has no
    // counterpart for the other two, which end with status 3 and the kind `unsupported`.
    let text_file = rig.config.join("walk.txt");
    std::fs::write(&text_file, "one\ntwo\nthree\n").unwrap();
    let path = text_file.to_str().unwrap();
    if labels {
        let machines = rig.go(&stranger, None, &["machine", "ls"], true);
        let list = machines.ok(kind, "machine_ls")["result"].clone();
        assert_eq!(list[0]["origin"], "host", "{list}");
        let own_name = list[0]["name"].as_str().expect("a name").to_owned();
        let read = rig.go(
            &stranger,
            None,
            &["file", "read", path, "--offset", "2", "--limit", "1"],
            true,
        );
        let result = &read.ok(kind, "file_read")["result"];
        assert_eq!(result["text"], "two\n", "{result}");
        assert_eq!(
            (&result["first"], &result["last"], &result["lines"]),
            (&2.into(), &2.into(), &3.into())
        );
        // The machine by the name the list showed; a name that is not in the list is not found (status 1).
        rig.cmd(&["file", "read", path, "--on", &own_name])
            .ok(kind, "file_read");
        rig.cmd(&["file", "read", path, "--on", "no-such-machine"])
            .failed(1, "not_found");
        rig.cmd(&["file", "read", "/nonexistent/dogr-file"])
            .failed(1, "not_found");
        // A file that is not text (bytes that are not UTF-8; a NUL byte alone is still text to the core) is the
        // person's to change: status 2.
        let binary = rig.config.join("walk.bin");
        std::fs::write(&binary, [0xffu8, 0xfe, 0xfd, 0]).unwrap();
        rig.cmd(&["file", "read", binary.to_str().unwrap()])
            .failed(2, "protocol");
        let doc = rig.cmd(&["doc", "get", "dgr-never-written"]);
        let result = &doc.ok(kind, "doc_get")["result"];
        assert_eq!(result["version"], 0, "{result}");
        assert!(result["value"].is_null(), "{result}");
        // `--redact` hides the machine's name and refuses what it cannot hide.
        let redacted = rig.cmd(&["--redact", "machine", "ls"]);
        let text = serde_json::to_string(redacted.ok(kind, "machine_ls")).unwrap();
        assert!(!text.contains(&own_name), "{text}");
        assert_eq!(rig.cmd(&["--redact", "doc", "get", "x"]).code, 2);

        // `doc set` writes only on the version that was read. A first write names version 0 and gives version 1; the
        // value reads back; the old version is then a conflict (status 1) and changes nothing; a value from the
        // standard input is the same write; and what the person must change is refused before anything is sent (status 2).
        let first = rig.cmd(&[
            "doc",
            "set",
            "dgr-walk-doc",
            "--version",
            "0",
            "--value",
            r#"{"n":1}"#,
        ]);
        assert_eq!(first.ok(kind, "doc_set")["result"]["version"], 1);
        let back = rig.cmd(&["doc", "get", "dgr-walk-doc"]);
        let result = &back.ok(kind, "doc_get")["result"];
        assert_eq!(
            (&result["version"], &result["value"]),
            (&1.into(), &serde_json::json!({"n": 1}))
        );
        rig.cmd(&[
            "doc",
            "set",
            "dgr-walk-doc",
            "--version",
            "0",
            "--value",
            "2",
        ])
        .failed(1, "conflict");
        let piped = rig.cmd_with_input(
            &["doc", "set", "dgr-walk-doc", "--version", "1", "--stdin"],
            b"[1, 2]",
        );
        assert_eq!(piped.ok(kind, "doc_set")["result"]["version"], 2);
        let back = rig.cmd(&["doc", "get", "dgr-walk-doc"]);
        assert_eq!(
            back.ok(kind, "doc_get")["result"]["value"],
            serde_json::json!([1, 2])
        );
        rig.cmd(&[
            "doc",
            "set",
            "dgr-walk-doc",
            "--version",
            "2",
            "--value",
            "null",
        ])
        .failed(2, "protocol");
        rig.cmd(&[
            "doc",
            "set",
            "dgr-walk-doc",
            "--version",
            "2",
            "--value",
            "plain words",
        ])
        .failed(2, "unsupported");
        assert_eq!(
            rig.cmd(&["doc", "set", "dgr-walk-doc", "--value", "1"])
                .code,
            2
        );
        assert_eq!(
            rig.cmd(&[
                "--redact",
                "doc",
                "set",
                "x",
                "--version",
                "0",
                "--value",
                "1"
            ])
            .code,
            2
        );
        // The refused writes changed nothing.
        let back = rig.cmd(&["doc", "get", "dgr-walk-doc"]);
        assert_eq!(back.ok(kind, "doc_get")["result"]["version"], 2);

        // `exec` runs a program beside the terminals. A piped answer is the envelope: the program's text, its code and
        // its time. The tool's own status is 0 when the program ended with 0 and 5 when it did not (its code is in the
        // envelope, which is `ok` because the command worked).
        let hi = rig.cmd(&["exec", "--", "echo", "hi"]);
        let result = &hi.ok(kind, "exec")["result"];
        assert_eq!(
            (&result["stdout"], &result["code"]),
            (&"hi\n".into(), &0.into())
        );
        let line = rig.cmd(&[
            "exec",
            "--env",
            "DGR_X=one",
            "--line",
            "echo \"$DGR_X\"; echo oops >&2; exit 3",
        ]);
        assert_eq!(line.code, 5, "{}", line.stderr);
        let envelope = line.envelope.as_ref().expect("an envelope");
        assert_eq!(envelope["ok"], true, "{envelope}");
        let result = &envelope["result"];
        assert_eq!(
            (&result["stdout"], &result["stderr"], &result["code"]),
            (&"one\n".into(), &"oops\n".into(), &3.into())
        );
        // The standard input goes to the program when `--stdin` asks for it, and its bytes arrive exactly.
        let cat = rig.cmd_with_input(&["exec", "--stdin", "--", "cat"], b"from the pipe");
        assert_eq!(cat.ok(kind, "exec")["result"]["stdout"], "from the pipe");
        // A limit ends the program, which is a failure of the program (status 5), told in the envelope.
        let slow = rig.cmd(&["exec", "--timeout", "0.5", "--", "sleep", "20"]);
        assert_eq!(slow.code, 5, "{}", slow.stderr);
        assert_eq!(slow.envelope.as_ref().unwrap()["result"]["timed_out"], true);
        // A folder, a machine nobody has, and a program that cannot start: the folder is used, the others are refused.
        let folder = rig.config.to_str().unwrap();
        let here = rig.cmd(&["exec", "--cwd", folder, "--", "pwd", "-P"]);
        let printed = here.ok(kind, "exec")["result"]["stdout"]
            .as_str()
            .unwrap()
            .trim_end()
            .to_owned();
        assert_eq!(
            std::fs::canonicalize(&printed).unwrap(),
            std::fs::canonicalize(folder).unwrap()
        );
        rig.cmd(&["exec", "--on", "no-such-machine", "--", "true"])
            .failed(1, "not_found");
        // (the core refuses it in its own words: status 1, as for any refusal the person cannot fix by a flag).
        rig.cmd(&["exec", "--", "dogr-no-such-program"])
            .failed(1, "protocol");
        // No program and both forms are the person's to change, before anything is sent.
        assert_eq!(rig.cmd(&["exec"]).code, 2);
        assert_eq!(rig.cmd(&["exec", "--line", "true", "--", "true"]).code, 2);
        assert_eq!(rig.cmd(&["--redact", "exec", "--", "true"]).code, 2);

        // `put` saves a file beside the terminal, on the terminal's own machine, and answers with its path.
        let picture = rig.config.join("shot.bin");
        let bytes: Vec<u8> = (0..=255u8).collect();
        std::fs::write(&picture, &bytes).unwrap();
        let put = rig.cmd(&["put", &address, "--file", picture.to_str().unwrap()]);
        let saved = put.ok(kind, "put")["result"].clone();
        assert_eq!(saved["bytes"], 256, "{saved}");
        let saved_path = saved["path"].as_str().expect("a path").to_owned();
        assert!(saved_path.ends_with("shot.bin"), "{saved_path}");
        assert_eq!(std::fs::read(&saved_path).unwrap(), bytes);
        // The same name again lands beside the first one under another name, and the first stays as it was.
        let again = rig.cmd(&["put", &address, "--file", picture.to_str().unwrap()]);
        let second = again.ok(kind, "put")["result"]["path"]
            .as_str()
            .expect("a path")
            .to_owned();
        assert_ne!(second, saved_path);
        assert_eq!(std::fs::read(&saved_path).unwrap(), bytes);
        // From the pipe, with a name of its own; the text form (on a terminal) is the path alone, which the JSON
        // form's `result.path` also is.
        let piped = rig.cmd_with_input(
            &["put", &address, "--stdin", "--name", "piped.txt"],
            b"from the pipe",
        );
        let piped_path = piped.ok(kind, "put")["result"]["path"]
            .as_str()
            .expect("a path")
            .to_owned();
        assert_eq!(std::fs::read(&piped_path).unwrap(), b"from the pipe");
        // Nothing was typed into the terminal: its screen never shows the file's name.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let screen = rig.cmd(&["read", &address]);
        let shown = screen.ok(kind, "read")["result"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(!shown.contains("piped.txt"), "{shown}");
        // The empty file is a file too.
        let empty = rig.cmd_with_input(&["put", &address, "--stdin", "--name", "empty"], b"");
        let empty_path = empty.ok(kind, "put")["result"]["path"]
            .as_str()
            .expect("a path")
            .to_owned();
        assert!(std::fs::read(&empty_path).unwrap().is_empty());
        // A name with a folder in it is the person's to change, before anything is sent.
        let refused = rig.cmd_with_input(&["put", &address, "--stdin", "--name", "a/b"], b"x");
        assert_eq!(refused.code, 2, "{}", refused.stderr);
        // A person who did not make the terminal is refused, and `--force` allows it.
        let refused = rig.go(
            &stranger,
            None,
            &["put", &address, "--file", picture.to_str().unwrap()],
            true,
        );
        assert_eq!(refused.code, 2, "{}", refused.stderr);
        assert!(refused.stderr.contains("--force"), "{}", refused.stderr);
        rig.go(
            &stranger,
            None,
            &[
                "put",
                &address,
                "--file",
                picture.to_str().unwrap(),
                "--force",
            ],
            true,
        )
        .ok(kind, "put");
        assert_eq!(
            rig.cmd(&["--redact", "put", &address, "--file", "x"]).code,
            2
        );

        // `file edit` replaces exact texts, all or none. The answer is the path and the new size; the file is as it
        // was after every refusal (D41).
        let notes = rig.config.join("edit.txt");
        std::fs::write(&notes, "alpha\nbeta\ngamma\n").unwrap();
        let notes_path = notes.to_str().unwrap();
        let edit = rig.cmd(&[
            "file", "edit", notes_path, "--old", "beta", "--new", "BETA", "--old", "gamma\n",
            "--new", "",
        ]);
        let result = &edit.ok(kind, "file_edit")["result"];
        assert_eq!(result["path"], notes_path, "{result}");
        assert_eq!(result["bytes"], "alpha\nBETA\n".len(), "{result}");
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "alpha\nBETA\n");
        // A text that is not found once is a conflict (status 1) and nothing changes, even when the other
        // replacement was good.
        rig.cmd(&[
            "file", "edit", notes_path, "--old", "alpha", "--new", "x", "--old", "nowhere",
            "--new", "y",
        ])
        .failed(1, "conflict");
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "alpha\nBETA\n");
        // A relative path needs the folder it starts from: without it the line is refused before the core is
        // asked (status 2); with it the edit is made.
        rig.cmd(&["file", "edit", "edit.txt", "--old", "alpha", "--new", "x"])
            .failed(2, "protocol");
        let relative = rig.cmd(&[
            "file",
            "edit",
            "edit.txt",
            "--cwd",
            rig.config.to_str().unwrap(),
            "--old",
            "alpha",
            "--new",
            "ALPHA",
        ]);
        assert_eq!(relative.ok(kind, "file_edit")["result"]["path"], notes_path);
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "ALPHA\nBETA\n");
        // A machine nobody has is not found; a count that does not pair, and `--redact`, are the line's mistakes.
        rig.cmd(&[
            "file",
            "edit",
            notes_path,
            "--on",
            "no-such-machine",
            "--old",
            "a",
            "--new",
            "b",
        ])
        .failed(1, "not_found");
        assert_eq!(
            rig.cmd(&[
                "file", "edit", notes_path, "--old", "a", "--old", "b", "--new", "c"
            ])
            .code,
            2
        );
        assert_eq!(
            rig.cmd(&[
                "--redact", "file", "edit", notes_path, "--old", "a", "--new", "b"
            ])
            .code,
            2
        );
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "ALPHA\nBETA\n");

        // `file write` makes a whole file from a file of this computer or from the pipe, and bytes of every value
        // arrive unchanged. It makes only what is not there; a file that is there is a conflict (status 1, the word
        // `file_exists`) that changes nothing, until `--replace` says it may (D42).
        let made = rig.config.join("made").join("deeper").join("bytes.bin");
        let made_path = made.to_str().unwrap();
        let written = rig.cmd(&[
            "file",
            "write",
            made_path,
            "--from",
            picture.to_str().unwrap(),
        ]);
        let result = &written.ok(kind, "file_write")["result"];
        assert_eq!(result["path"], made_path, "{result}");
        assert_eq!(result["bytes"], 256, "{result}");
        assert_eq!(std::fs::read(&made).unwrap(), bytes);
        let conflict = rig.cmd_with_input(&["file", "write", made_path, "--stdin"], b"other");
        let error = conflict.failed(1, "conflict");
        assert_eq!(error["error"]["action"], "file_exists", "{error}");
        assert_eq!(std::fs::read(&made).unwrap(), bytes);
        // From the pipe with `--replace`: bytes that are not text (a zero, a byte that is not UTF-8, both line ends).
        let odd: &[u8] = &[0, 0xff, b'\n', b'\r', 0x80];
        let replaced =
            rig.cmd_with_input(&["file", "write", made_path, "--stdin", "--replace"], odd);
        assert_eq!(replaced.ok(kind, "file_write")["result"]["bytes"], 5);
        assert_eq!(std::fs::read(&made).unwrap(), odd);
        // The empty file is a file too, and a second empty write is a conflict like any other.
        let nothing = rig.config.join("nothing");
        let nothing_path = nothing.to_str().unwrap();
        let empty = rig.cmd_with_input(&["file", "write", nothing_path, "--stdin"], b"");
        assert_eq!(empty.ok(kind, "file_write")["result"]["bytes"], 0);
        assert!(nothing.exists());
        rig.cmd_with_input(&["file", "write", nothing_path, "--stdin"], b"")
            .failed(1, "conflict");
        // A relative path needs the folder it starts from: without it the line is refused before the core is asked
        // (status 2); with it the file is made there.
        rig.cmd_with_input(&["file", "write", "rel.txt", "--stdin"], b"x")
            .failed(2, "protocol");
        assert!(!rig.config.join("rel.txt").exists());
        let relative = rig.cmd_with_input(
            &[
                "file",
                "write",
                "rel.txt",
                "--cwd",
                rig.config.to_str().unwrap(),
                "--stdin",
            ],
            b"rel",
        );
        assert_eq!(
            relative.ok(kind, "file_write")["result"]["path"],
            rig.config.join("rel.txt").to_str().unwrap()
        );
        assert_eq!(std::fs::read(rig.config.join("rel.txt")).unwrap(), b"rel");
        // A machine nobody has is not found, and nothing is written for it; the line's own mistakes are status 2.
        let stranger_file = rig.config.join("stranger.txt");
        let stranger_path = stranger_file.to_str().unwrap();
        rig.cmd_with_input(
            &[
                "file",
                "write",
                stranger_path,
                "--on",
                "no-such-machine",
                "--stdin",
                "--replace",
            ],
            b"x",
        )
        .failed(1, "not_found");
        assert!(!stranger_file.exists());
        assert_eq!(rig.cmd(&["file", "write", stranger_path]).code, 2);
        assert_eq!(
            rig.cmd_with_input(
                &["--redact", "file", "write", stranger_path, "--stdin"],
                b"x"
            )
            .code,
            2
        );
        assert!(!stranger_file.exists());
    } else {
        let machines = rig.go(&stranger, None, &["machine", "ls"], true);
        let list = machines.ok(kind, "machine_ls")["result"].clone();
        assert_eq!(list[0]["origin"], "host", "{list}");
        assert_eq!(list[0]["link"], "connected", "{list}");
        let own_name = list[0]["name"].as_str().expect("a name").to_owned();
        // `--redact` replaces the name and the id. The name is looked at in the entry only: Rex's default name
        // (`rex`) is also the word of the backend kind in the envelope.
        let redacted = rig.cmd(&["--redact", "machine", "ls"]);
        let hidden = &redacted.ok(kind, "machine_ls")["result"][0];
        assert_ne!(hidden["name"], own_name, "{hidden}");
        assert_ne!(hidden["id"], list[0]["id"], "{hidden}");
        assert_eq!(hidden["origin"], "host", "{hidden}");
        // Rex runs programs only inside its terminals, so `exec` has no way there either.
        for args in [
            &["file", "read", path][..],
            &["doc", "get", "notes"],
            &["doc", "set", "notes", "--version", "0", "--value", "1"],
            &["exec", "--", "true"],
            &["put", &address, "--file", path],
            &["file", "edit", path, "--old", "a", "--new", "b"],
            &["file", "write", path, "--from", path, "--replace"],
        ] {
            rig.go(&stranger, None, args, true).failed(3, "unsupported");
        }
    }

    // `layout`: herdr-core keeps its layout in a document, so every change ends with status 3, also for a person who
    // did not make the terminal (what the backend cannot do is said before `--force` is asked for). Rex changes its
    // windows, and the terminals a split or a new window starts are ours without further ado.
    let mut extra: Vec<String> = Vec::new();
    if labels {
        for args in [
            &["layout", "new-window", &address][..],
            &["layout", "split", &address, "--place", "below"],
            &["layout", "swap", &address, &address],
        ] {
            rig.cmd(args).failed(3, "unsupported");
            rig.go(&stranger, None, args, true).failed(3, "unsupported");
        }
    } else {
        // A stranger may not rearrange it; a share outside 0 to 1 is the person's to change.
        let refused = rig.go(&stranger, None, &["layout", "split", &address], true);
        assert_eq!(refused.code, 2, "{}", refused.stderr);
        assert!(refused.stderr.contains("--force"), "{}", refused.stderr);
        assert_eq!(
            rig.cmd(&["layout", "split", &address, "--ratio", "1.5"])
                .code,
            2
        );

        // A split below: one new terminal in the same session, and it is ours (the swap that follows needs both).
        let known = addresses(&rig.cmd(&["ls"]), kind);
        rig.cmd(&[
            "layout", "split", &address, "--place", "below", "--ratio", "0.4",
        ])
        .ok(kind, "layout");
        let now = addresses(&rig.cmd(&["ls"]), kind);
        let started: Vec<&String> = now.iter().filter(|a| !known.contains(a)).collect();
        assert_eq!(started.len(), 1, "one new terminal: {known:?} -> {now:?}");
        let second = started[0].clone();
        let session_of = |a: &str| a.rsplit_once('/').map(|(s, _)| s.to_owned());
        assert_eq!(session_of(&second), session_of(&address));
        extra.push(second.clone());

        rig.cmd(&["layout", "swap", &address, &second])
            .ok(kind, "layout");
        // After the swap the new terminal is the upper one. They sit one above the other, so the border between
        // them is named as a vertical stack.
        rig.cmd(&[
            "layout", "resize", &second, &address, "--along", "vertical", "--ratio", "0.6",
        ])
        .ok(kind, "layout");
        // The server's own refusal comes back as it is: there is no border between side-by-side parts here.
        let refused = rig.cmd(&[
            "layout",
            "resize",
            &second,
            &address,
            "--along",
            "horizontal",
            "--ratio",
            "0.6",
        ]);
        assert_eq!(refused.code, 2, "{}", refused.stderr);
        rig.cmd(&["layout", "move", &second, &address, "--place", "right"])
            .ok(kind, "layout");

        // A new window adds one terminal to the session and prints its address.
        let known = addresses(&rig.cmd(&["ls"]), kind);
        rig.cmd(&["layout", "new-window", &address])
            .ok(kind, "layout");
        let now = addresses(&rig.cmd(&["ls"]), kind);
        let started: Vec<&String> = now.iter().filter(|a| !known.contains(a)).collect();
        assert_eq!(started.len(), 1, "one new terminal: {known:?} -> {now:?}");
        extra.push(started[0].clone());
    }

    // `--redact` hides the address, the folder and the labels in a list.
    let redacted = rig.cmd(&["ls", "--redact"]);
    let text = redacted.envelope.as_ref().unwrap().to_string();
    assert!(!text.contains(&address), "{text}");
    assert!(!text.contains(&rig.path()), "{text}");

    // The way out: kill, then remove what is left. The terminal is gone from the list at the end. What `layout` started
    // goes first, so the session of the terminal is empty when it is removed.
    for terminal in &extra {
        rig.cmd(&["kill", terminal]).ok(kind, "kill");
    }
    rig.cmd(&["kill", &address]).ok(kind, "kill");
    rig.cmd(&["rm", &address]).ok(kind, "rm");
    let last = addresses(&rig.cmd(&["ls"]), kind);
    assert!(!last.contains(&address), "{address} is still listed");
    // The terminal is forgotten: a second `rm` of it is refused as not ours, with no side effect.
    let again = rig.cmd(&["rm", &address]);
    assert_eq!(again.code, 2, "{}", again.stderr);

    assert_eq!(
        rig.scratch.shutdown(),
        Vec::<u32>::new(),
        "processes left behind"
    );
}

/// A saved connection is read-only until `--write`; the variable and the current connection choose the backend.
///
/// * `kind` - `herdr` or `rex`.
/// * `name` - a name for the configuration folder.
// TEST:live_terminals[a_saved_connection_is_read_only_until_it_is_allowed_to_write]
fn saved(kind: &str, name: &str) {
    let mut rig = Rig::start(kind, name);
    let config = rig.config.clone();
    // Save it (read-only) and make it current: no flag is needed from now on.
    let flag = rig.flag();
    let saved = rig.go(&config, None, &["use", "lab", &flag], false);
    assert_eq!(saved.code, 0, "{}", saved.stderr);
    assert_eq!(saved.envelope.unwrap()["current"], "lab");
    rig.go(&config, None, &["ls"], false).ok(kind, "ls");
    let envelope = rig.go(&config, None, &["info"], false);
    assert_eq!(envelope.envelope.unwrap()["kind"], kind);

    // Reading works; every change is refused with the way to allow it, also for `run`.
    let start = start_args(kind);
    let refused = rig.go(&config, None, &start, false);
    let error = refused.failed(2, "unsupported");
    assert_eq!(error["error"]["action"], "invalid_input", "{error}");
    assert!(
        refused.stderr.contains("dgrs use lab --write"),
        "{}",
        refused.stderr
    );
    assert!(addresses(&rig.go(&config, None, &["ls"], false), kind).is_empty());
    // A program run beside the terminals is a change too, and so are a document write and a file edit (herdr-core:
    // the refusal says how to allow it, and the file stays as it was).
    if kind == "herdr" {
        let doomed = rig.config.join("read-only.txt");
        std::fs::write(&doomed, "keep\n").unwrap();
        let doomed = doomed.to_str().unwrap().to_owned();
        for args in [
            &["exec", "--", "true"][..],
            &["file", "edit", &doomed, "--old", "keep", "--new", "lost"],
            &["file", "write", &doomed, "--stdin", "--replace"],
            &[
                "doc",
                "set",
                "dgr-lab-doc",
                "--version",
                "0",
                "--value",
                "1",
            ],
        ] {
            let refused = rig.go(&config, None, args, false);
            refused.failed(2, "unsupported");
            assert!(
                refused.stderr.contains("dgrs use lab --write"),
                "{args:?}: {}",
                refused.stderr
            );
        }
        assert_eq!(std::fs::read_to_string(&doomed).unwrap(), "keep\n");
    }

    // Allowed to write: a terminal can be started and ended, and the variable names the connection as well.
    rig.go(&config, None, &["use", "lab", "--write"], false);
    let run = rig.go(&config, Some("lab"), &start, false);
    assert_eq!(run.ok(kind, "run")["backend"]["connection"], "lab");
    let listed = addresses(&rig.go(&config, Some("lab"), &["ls"], false), kind);
    assert_eq!(listed.len(), 1, "{listed:?}");
    rig.go(&config, None, &["kill", &listed[0]], false)
        .ok(kind, "kill");
    rig.go(&config, None, &["rm", &listed[0]], false)
        .ok(kind, "rm");
    assert!(addresses(&rig.go(&config, None, &["ls"], false), kind).is_empty());
    if kind == "herdr" {
        rig.go(&config, None, &["exec", "--", "true"], false)
            .ok(kind, "exec");
        let doomed = rig.config.join("read-only.txt");
        rig.go(
            &config,
            None,
            &[
                "file",
                "edit",
                doomed.to_str().unwrap(),
                "--old",
                "keep",
                "--new",
                "changed",
            ],
            false,
        )
        .ok(kind, "file_edit");
        assert_eq!(std::fs::read_to_string(&doomed).unwrap(), "changed\n");
        let copy = rig.config.join("copy-of-read-only.txt");
        rig.go(
            &config,
            None,
            &[
                "file",
                "write",
                copy.to_str().unwrap(),
                "--from",
                doomed.to_str().unwrap(),
            ],
            false,
        )
        .ok(kind, "file_write");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "changed\n");
        rig.go(
            &config,
            None,
            &[
                "doc",
                "set",
                "dgr-lab-doc",
                "--version",
                "0",
                "--value",
                "1",
            ],
            false,
        )
        .ok(kind, "doc_set");
    }

    assert_eq!(
        rig.scratch.shutdown(),
        Vec::<u32>::new(),
        "processes left behind"
    );
}

/// Every terminal command goes through the tool on a scratch herdr-core.
// TEST:live_terminals[every_command_runs_through_the_tool_on_both_backends]
#[test]
#[ignore = "needs an hc program: set DOGR_SHELL_HC"]
fn every_command_runs_through_the_tool_on_herdr() {
    walk("herdr", "walk-herdr");
}

/// Every terminal command goes through the tool on a scratch Rex.
// TEST:live_terminals[every_command_runs_through_the_tool_on_both_backends]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn every_command_runs_through_the_tool_on_rex() {
    walk("rex", "walk-rex");
}

/// A saved connection is read-only until it is allowed to write, on a scratch herdr-core.
// TEST:live_terminals[a_saved_connection_is_read_only_until_it_is_allowed_to_write]
#[test]
#[ignore = "needs an hc program: set DOGR_SHELL_HC"]
fn a_saved_connection_is_read_only_until_it_is_allowed_to_write_on_herdr() {
    saved("herdr", "saved-herdr");
}

/// A saved connection is read-only until it is allowed to write, on a scratch Rex.
// TEST:live_terminals[a_saved_connection_is_read_only_until_it_is_allowed_to_write]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn a_saved_connection_is_read_only_until_it_is_allowed_to_write_on_rex() {
    saved("rex", "saved-rex");
}

/// Adds, lists, refuses and removes machines through the binary on a scratch Rex server, where a machine is a host
/// address (no network is used): what the tool added is its own, a second configuration folder is a stranger that
/// needs `--force`, a taken label and a request with a field of the other backend are refused with the right status,
/// a rename keeps the id and the addresses, and `connect` is a command Rex does not have.
// TEST:live_terminals[machines_are_added_and_removed_through_the_tool_on_rex]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn machines_are_added_and_removed_through_the_tool_on_rex() {
    let mut rig = Rig::start("rex", "machines-rex");
    let stranger = rig.config.join("stranger");
    std::fs::create_dir_all(&stranger).unwrap();
    let list = |who: &Path| {
        rig.go(who, None, &["machine", "ls"], true)
            .ok("rex", "machine_ls")["result"]
            .as_array()
            .expect("a list")
            .clone()
    };
    let own_id = list(&rig.config)[0]["id"].as_str().unwrap().to_owned();

    // Adding stores the name and the address; the answer is the stored entry with the id the server made.
    let added = rig.cmd(&[
        "machine",
        "add",
        "dgr-made-up",
        "--endpoint",
        "made-up.example.test",
    ]);
    let entry = added.ok("rex", "machine_add")["result"].clone();
    assert_eq!(entry["name"], "dgr-made-up", "{entry}");
    assert_eq!(entry["origin"], "address_book", "{entry}");
    assert_eq!(entry["endpoints"][0], "made-up.example.test", "{entry}");
    assert!(
        entry["id"].as_str().unwrap().starts_with("host:"),
        "{entry}"
    );
    assert_eq!(list(&rig.config).len(), 2);

    // The label compares without case, so the second add is refused and the first stays as it was.
    rig.cmd(&[
        "machine",
        "add",
        "DGR-MADE-UP",
        "--endpoint",
        "other.example.test",
    ])
    .failed(1, "conflict");
    assert_eq!(list(&rig.config)[1]["endpoints"][0], "made-up.example.test");
    // A field of the other backend or a missing address is the person's to change (status 2), and nothing is stored.
    rig.cmd(&[
        "machine",
        "add",
        "lab",
        "--ssh",
        "me@lab",
        "--endpoint",
        "x.example.test",
    ])
    .failed(2, "protocol");
    rig.cmd(&["machine", "add", "lab"]).failed(2, "protocol");
    rig.cmd(&[
        "machine",
        "add",
        "lab",
        "--endpoint",
        "x.example.test",
        "--temporary",
    ])
    .failed(2, "protocol");
    assert_eq!(list(&rig.config).len(), 2);

    // Another configuration folder did not add the host: it needs `--force`, which is the person's decision.
    let refused = rig.go(&stranger, None, &["machine", "rm", "dgr-made-up"], true);
    refused.failed(2, "unsupported");
    assert!(refused.stderr.contains("--force"), "{}", refused.stderr);
    assert_eq!(list(&rig.config).len(), 2);

    // The server itself and a name nobody has are not removable; `connect` is not a Rex command.
    rig.cmd(&["machine", "rm", &own_id])
        .failed(3, "unsupported");
    rig.cmd(&["machine", "rm", "nobody"]).failed(1, "not_found");
    rig.cmd(&["machine", "connect", "dgr-made-up"])
        .failed(3, "unsupported");

    // The tool that added it removes it by name; a second removal does not find it. The stranger can remove one
    // with `--force`, by the id the list showed.
    rig.cmd(&["machine", "rm", "dgr-made-up"])
        .ok("rex", "machine_rm");
    assert_eq!(list(&rig.config).len(), 1);
    rig.cmd(&["machine", "rm", "dgr-made-up"])
        .failed(1, "not_found");
    rig.cmd(&[
        "machine",
        "add",
        "second",
        "--endpoint",
        "second.example.test",
    ])
    .ok("rex", "machine_add");
    let second = list(&rig.config)[1]["id"].as_str().unwrap().to_owned();

    // A rename keeps the id and the addresses and leaves no second host; a name another host has (in any case) is a
    // conflict; the empty name, the server itself and a name nobody has are refused; another configuration folder
    // needs `--force`.
    let reply = rig
        .cmd(&["machine", "rename", "second", "third"])
        .ok("rex", "machine_rename")["result"]
        .clone();
    assert_eq!(reply["name"], "third");
    assert_eq!(reply["id"], second.as_str());
    let after = list(&rig.config);
    assert_eq!(after.len(), 2, "{after:?}");
    assert_eq!(after[1]["endpoints"][0], "second.example.test");
    rig.cmd(&[
        "machine",
        "add",
        "fourth",
        "--endpoint",
        "fourth.example.test",
    ])
    .ok("rex", "machine_add");
    rig.cmd(&["machine", "rename", "third", "FOURTH"])
        .failed(1, "conflict");
    rig.cmd(&["machine", "rename", "third", " "])
        .failed(2, "protocol");
    rig.cmd(&["machine", "rename", &own_id, "x"])
        .failed(3, "unsupported");
    rig.cmd(&["machine", "rename", "second", "x"])
        .failed(1, "not_found");
    let refused = rig.go(
        &stranger,
        None,
        &["machine", "rename", "third", "fifth"],
        true,
    );
    refused.failed(2, "unsupported");
    assert!(refused.stderr.contains("--force"), "{}", refused.stderr);
    rig.go(
        &stranger,
        None,
        &["machine", "rename", &second, "fifth", "--force"],
        true,
    )
    .ok("rex", "machine_rename");
    rig.cmd(&["machine", "rm", "fourth"])
        .ok("rex", "machine_rm");
    rig.go(
        &stranger,
        None,
        &["machine", "rm", &second, "--force"],
        true,
    )
    .ok("rex", "machine_rm");
    assert_eq!(list(&rig.config).len(), 1);

    assert_eq!(
        rig.scratch.shutdown(),
        Vec::<u32>::new(),
        "processes left behind"
    );
}

/// The machine commands on a scratch herdr-core that need no second computer: a target nothing listens on is refused
/// with words that say what happened and stores nothing, the core's own machine cannot be removed or connected, and a
/// request with an address of Rex is the person's to change. The success path (a machine reached through `sh -c`) is
/// run against the library in `tests/commands_herdr_live.rs`, which also stops the second session it starts.
// TEST:live_terminals[machine_commands_are_refused_through_the_tool_on_herdr]
#[test]
#[ignore = "needs an hc program: set DOGR_SHELL_HC"]
fn machine_commands_are_refused_through_the_tool_on_herdr() {
    let mut rig = Rig::start("herdr", "machines-herdr");
    let list = rig.cmd(&["machine", "ls"]).ok("herdr", "machine_ls")["result"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(list.len(), 1, "{list:?}");
    let own_name = list[0]["name"].as_str().unwrap().to_owned();
    let own_id = list[0]["id"].as_str().unwrap().to_owned();

    // The core's own machine is not an added one: by name and by id.
    rig.cmd(&["machine", "rm", &own_name])
        .failed(3, "unsupported");
    rig.cmd(&["machine", "connect", &own_id])
        .failed(3, "unsupported");
    rig.cmd(&["machine", "rm", "nobody"]).failed(1, "not_found");
    // A rename follows the same rules: the core's own machine is refused (before its new name is looked at), and a
    // name nobody has is not found.
    rig.cmd(&["machine", "rename", &own_name, "x"])
        .failed(3, "unsupported");
    rig.cmd(&["machine", "rename", &own_id, " "])
        .failed(3, "unsupported");
    rig.cmd(&["machine", "rename", "nobody", "x"])
        .failed(1, "not_found");
    // Rex's addresses and neither way are the person's to change.
    rig.cmd(&["machine", "add", "lab", "--endpoint", "x.example.test"])
        .failed(2, "protocol");
    rig.cmd(&["machine", "add", "lab"]).failed(2, "protocol");
    // Both ways at once is caught by the argument parser before any backend is chosen: status 2, no envelope.
    let both = rig.cmd(&["machine", "add", "lab", "--ssh", "me@lab", "--via", "sh -c"]);
    assert_eq!(
        (both.code, both.envelope.is_none()),
        (2, true),
        "{}",
        both.stderr
    );
    // A computer nothing listens on: the core says why, and no machine is left in the list.
    let nowhere = rig.cmd(&["machine", "add", "nowhere", "--ssh", "dogr@127.0.0.1:1"]);
    assert_ne!(nowhere.code, 0, "{}", nowhere.stderr);
    assert_eq!(
        nowhere.envelope.as_ref().unwrap()["ok"],
        false,
        "{:?}",
        nowhere.envelope
    );
    let after = rig.cmd(&["machine", "ls"]).ok("herdr", "machine_ls")["result"].clone();
    assert!(
        after
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["name"] != "nowhere"),
        "a refused machine stays in the list: {after}"
    );

    assert_eq!(
        rig.scratch.shutdown(),
        Vec::<u32>::new(),
        "processes left behind"
    );
}

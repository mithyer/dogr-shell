//! Black-box regression cases for checks that must precede backend connections or reads of local input.
//!
//! These are ordinary tests, not ignored tests or assertions of today's wrong behavior. Design sections 11.2, 11.3
//! and 11.4 record each round. Each case has private configuration, isolated home and XDG folders, and missing sockets
//! or conflicting source flags; no running backend is used.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// One command-line test's private configuration and missing backend address.
struct Case {
    /// The folder removed when the case ends, including when an assertion fails.
    dir: PathBuf,
}

impl Case {
    /// Creates an empty folder for this process and test; no backend is started.
    ///
    /// * `name` - the unique name of the test within this executable.
    ///
    /// Returns a case whose saved configuration cannot belong to the person running the tests.
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("cli-preflight-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the private test folder is created");
        Self { dir }
    }

    /// Builds a child process with only this case's connection configuration and isolated home/XDG folders.
    ///
    /// * `args` - the complete command line, including `shell` when it is needed.
    ///
    /// Returns the unstarted process; no shell or user's terminal is involved, and discovery variables cannot reach an
    /// owner's running herdr-core or Rex instance.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dgrs"));
        command
            .args(args)
            .env("DGRS_CONFIG_DIR", &self.dir)
            .env("HOME", self.dir.join("home"))
            .env("XDG_CONFIG_HOME", self.dir.join("xdg-config"))
            .env("XDG_STATE_HOME", self.dir.join("xdg-state"))
            .env("XDG_RUNTIME_DIR", self.dir.join("xdg-runtime"))
            .env_remove("DGRS_BACKEND")
            .env_remove("HC_SOCKET")
            .env_remove("HC_SESSION")
            .env_remove("DOGR_SHELL_HC")
            .env_remove("DOGR_SHELL_REX");
        command
    }

    /// Runs a backend command against a socket that cannot exist outside this case's folder.
    ///
    /// * `args` - the words after `dgrs shell --rex=...`.
    ///
    /// Returns the exit status and captured streams, without starting any backend.
    fn offline(&self, args: &[&str]) -> Output {
        let address = format!("--rex={}", self.dir.join("missing.sock").display());
        self.command(&["shell", &address])
            .args(args)
            .output()
            .expect("the tool starts and ends")
    }

    /// Runs an offline backend command with a small input that reaches EOF before the child is awaited.
    ///
    /// * `args` - the words after `dgrs shell --rex=...`.
    /// * `bytes` - at most 1 KiB of input, small enough not to fill the pipe before its reader runs.
    ///
    /// Returns the captured result; nothing is sent to a backend because the selected socket does not exist.
    fn offline_with_input(&self, args: &[&str], bytes: &[u8]) -> Output {
        assert!(
            bytes.len() <= 1024,
            "this helper only writes small documents"
        );
        let address = format!("--rex={}", self.dir.join("missing.sock").display());
        let mut child = self
            .command(&["shell", &address])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the tool starts");
        let mut input = child.stdin.take().expect("the child has a pipe");
        let written = input.write_all(bytes);
        // EOF matters: JSON validation can only be required after the document has finished arriving.
        drop(input);
        // Reap before asserting about the write, so even an unexpected early refusal leaves no child behind.
        let output = child.wait_with_output().expect("the tool ends");
        written.expect("the small document is written");
        output
    }

    /// Runs a command while its input pipe stays open and empty, as a producer that has not sent data yet.
    ///
    /// * `args` - the complete command line whose local error must be reported without reading input.
    ///
    /// Returns the captured refusal. Fails if the command waits for input; the deadline bounds the test, and only
    /// this test's child is killed on failure, so a regression cannot leave a waiting process behind.
    fn with_open_stdin(&self, args: &[&str]) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the tool starts");
        let input = child.stdin.take().expect("the child has a pipe");
        let deadline = Instant::now() + Duration::from_secs(3);
        let exited = loop {
            if child
                .try_wait()
                .expect("the child can be checked")
                .is_some()
            {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // Keep the pipe open until after exit or kill: closing it earlier would hide an unwanted read behind EOF.
        if !exited {
            let _ = child.kill();
        }
        drop(input);
        let output = child.wait_with_output().expect("the tool is reaped");
        assert!(
            exited,
            "an invalid command must be refused without waiting for stdin; the child was killed after 3 seconds"
        );
        output
    }

    /// Runs an offline `dgrs shell --rex=<missing>` command while its input pipe stays open and empty.
    ///
    /// * `args` - the words after `dgrs shell --rex=...`.
    ///
    /// Returns the captured refusal, failing if the command waits for stdin.
    fn offline_with_open_stdin(&self, args: &[&str]) -> Output {
        let address = format!("--rex={}", self.dir.join("missing.sock").display());
        let mut full = Vec::with_capacity(args.len() + 2);
        full.push("shell");
        full.push(&address);
        full.extend_from_slice(args);
        self.with_open_stdin(&full)
    }
}

impl Drop for Case {
    /// Removes this test's configuration and input files, including on an assertion failure.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Checks a user-input refusal, including its reason: status 2 alone can hide a missing backend or another error.
///
/// * `output` - the captured command result.
/// * `reason` - a stable fragment describing the invalid input, rather than a connection or source-read failure.
fn assert_refused(output: &Output, reason: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(output.stdout.is_empty(), "no envelope before a connection");
    assert!(
        stderr.contains(reason),
        "expected {reason:?}; stderr: {stderr}"
    );
}

/// An explicit backend must bypass a broken saved address book for `ls`, just as it already does for `info`.
// TEST:cli_preflight[an_explicit_backend_bypasses_broken_saved_connections]
#[test]
fn an_explicit_backend_bypasses_broken_saved_connections() {
    let case = Case::new("explicit-backend");
    let baseline = case.offline(&["ls"]);
    assert_eq!(
        baseline.status.code(),
        Some(1),
        "the private socket is absent"
    );
    assert!(baseline.stdout.is_empty());

    // A truncated address book is unrelated to a backend named on this command line; it must not be rewritten.
    let path = case.dir.join("connections.json");
    let broken = b"{\"current\":";
    std::fs::write(&path, broken).unwrap();
    let showing = case.offline(&["info"]);
    assert_eq!(showing.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&showing.stderr).contains("connections.json"));

    let explicit = case.offline(&["ls"]);
    assert_eq!(std::fs::read(&path).unwrap(), broken);
    assert_eq!(explicit.status.code(), baseline.status.code());
    assert_eq!(explicit.stdout, baseline.stdout);
    assert_eq!(
        String::from_utf8_lossy(&explicit.stderr),
        String::from_utf8_lossy(&baseline.stderr),
        "an explicit address must not depend on the unused address book"
    );
}

/// An invalid split share is a local argument error even when the selected backend is not running (D33).
// TEST:cli_preflight[invalid_layout_ratios_are_rejected_before_connecting]
#[test]
fn invalid_layout_ratios_are_rejected_before_connecting() {
    let case = Case::new("layout-ratio");
    for ratio in ["0", "1", "NaN", "inf"] {
        let ratio = format!("--ratio={ratio}");
        let output = case.offline(&["layout", "split", "session/block", &ratio]);
        assert_refused(&output, "--ratio needs a number above 0 and below 1");
    }
}

/// Zero, non-finite and over-one-day waits must be diagnosed as bad time limits, not as connection failures (D32).
// TEST:cli_preflight[invalid_wait_limits_are_rejected_before_connecting]
#[test]
fn invalid_wait_limits_are_rejected_before_connecting() {
    let case = Case::new("wait-limit");
    for seconds in ["0", "86401", "NaN", "inf"] {
        let timeout = format!("--timeout={seconds}");
        let output = case.offline(&["wait", "session/block", &timeout]);
        assert_refused(
            &output,
            "--timeout needs a number of seconds above 0 and at most 86400",
        );
    }
}

/// A malformed environment pair can be rejected without opening a backend or executing a program (D38).
// TEST:cli_preflight[invalid_exec_environment_is_rejected_before_connecting]
#[test]
fn invalid_exec_environment_is_rejected_before_connecting() {
    let case = Case::new("exec-env");
    for pair in ["NO_EQUALS", "=value"] {
        let output = case.offline(&["exec", "--env", pair, "--", "true"]);
        assert_refused(&output, "--env is written NAME=VALUE");
    }
}

/// A document value typed on the command line must be valid JSON before any backend is contacted (D39).
// TEST:cli_preflight[invalid_document_json_is_rejected_before_connecting]
#[test]
fn invalid_document_json_is_rejected_before_connecting() {
    let case = Case::new("doc-json");
    let output = case.offline(&["doc", "set", "notes", "--version", "0", "--value", "{"]);
    assert_refused(&output, "the value is not JSON");
}

/// A refused redacted upload must not try to open its local source, even when that source is missing (D40).
// TEST:cli_preflight[redacted_put_is_rejected_before_opening_its_source]
#[test]
fn redacted_put_is_rejected_before_opening_its_source() {
    let case = Case::new("redact-put-file");
    let missing = case.dir.join("missing-input.bin");
    let output = case
        .command(&[
            "shell",
            "--redact",
            "put",
            "session/block",
            "--file",
            missing.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_refused(&output, "cannot be redacted");
}

/// A refused redacted file write must not open the `--from` source before explaining the refusal (D42).
// TEST:cli_preflight[redacted_file_write_is_rejected_before_opening_its_source]
#[test]
fn redacted_file_write_is_rejected_before_opening_its_source() {
    let case = Case::new("redact-write-file");
    let missing = case.dir.join("missing-input.bin");
    let output = case
        .command(&[
            "shell",
            "--redact",
            "file",
            "write",
            "/tmp/not-written",
            "--from",
            missing.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_refused(&output, "cannot be redacted");
}

/// Redaction cannot protect a program's output, so an `exec` refusal must not wait for its input producer (D38).
// TEST:cli_preflight[redacted_exec_is_rejected_before_reading_stdin]
#[test]
fn redacted_exec_is_rejected_before_reading_stdin() {
    let case = Case::new("redact-exec-stdin");
    let output = case.with_open_stdin(&["shell", "--redact", "exec", "--stdin", "--", "true"]);
    assert_refused(&output, "cannot be redacted");
}

/// A document write that cannot be redacted must be refused without waiting for a JSON input producer (D39).
// TEST:cli_preflight[redacted_document_set_is_rejected_before_reading_stdin]
#[test]
fn redacted_document_set_is_rejected_before_reading_stdin() {
    let case = Case::new("redact-doc-stdin");
    let output = case.with_open_stdin(&[
        "shell",
        "--redact",
        "doc",
        "set",
        "notes",
        "--version",
        "0",
        "--stdin",
    ]);
    assert_refused(&output, "cannot be redacted");
}

/// A redacted upload is invalid before the first byte arrives on its input pipe (D40).
// TEST:cli_preflight[redacted_put_is_rejected_before_reading_stdin]
#[test]
fn redacted_put_is_rejected_before_reading_stdin() {
    let case = Case::new("redact-put-stdin");
    let output = case.with_open_stdin(&[
        "shell",
        "--redact",
        "put",
        "session/block",
        "--stdin",
        "--name",
        "sample.bin",
    ]);
    assert_refused(&output, "cannot be redacted");
}

/// A redacted file write must be refused even when its input producer has not sent anything yet (D42).
// TEST:cli_preflight[redacted_file_write_is_rejected_before_reading_stdin]
#[test]
fn redacted_file_write_is_rejected_before_reading_stdin() {
    let case = Case::new("redact-write-stdin");
    let output = case.with_open_stdin(&[
        "shell",
        "--redact",
        "file",
        "write",
        "/tmp/not-written",
        "--stdin",
    ]);
    assert_refused(&output, "cannot be redacted");
}

/// A malformed or zero-sized terminal grid is a local argument error, not a backend connection failure.
// TEST:cli_preflight[invalid_run_sizes_are_rejected_before_connecting]
#[test]
fn invalid_run_sizes_are_rejected_before_connecting() {
    let case = Case::new("run-size");
    for size in ["0x24", "80x0", "1001x24", "80by24"] {
        let output = case.offline(&["run", "--size", size]);
        assert_refused(&output, "a grid is written COLUMNSxROWS");
    }
}

/// Labels on a new terminal must have a nonempty key and an equals sign before any connection is opened.
// TEST:cli_preflight[invalid_run_labels_are_rejected_before_connecting]
#[test]
fn invalid_run_labels_are_rejected_before_connecting() {
    let case = Case::new("run-label");
    for label in ["NO_EQUALS", "=value"] {
        let output = case.offline(&["run", "--label", label]);
        assert_refused(&output, "a label is written key=value");
    }
}

/// Editing labels has the same local syntax requirement as starting a terminal with them.
// TEST:cli_preflight[invalid_label_updates_are_rejected_before_connecting]
#[test]
fn invalid_label_updates_are_rejected_before_connecting() {
    let case = Case::new("label-update");
    for label in ["NO_EQUALS", "=value"] {
        let output = case.offline(&["label", "session/block", label]);
        assert_refused(&output, "a label is written key=value");
    }
}

/// Key spelling and duplicate modifiers come from a shared vocabulary; checking them needs no terminal lookup.
// TEST:cli_preflight[invalid_keys_are_rejected_before_connecting]
#[test]
fn invalid_keys_are_rejected_before_connecting() {
    let case = Case::new("key-name");
    for key in ["not-a-key", "ctrl+ctrl+c", "ctrl+"] {
        let output = case.offline(&["keys", "session/block", key]);
        assert_refused(&output, "not a key the library can send on every backend");
    }
}

/// An empty output needle is invalid whether the caller supplies a valid timeout or leaves the default.
// TEST:cli_preflight[empty_wait_output_is_rejected_before_connecting]
#[test]
fn empty_wait_output_is_rejected_before_connecting() {
    let case = Case::new("wait-output");
    for args in [
        &["wait", "session/block", "--output", ""][..],
        &["wait", "session/block", "--output", "", "--timeout", "1"][..],
    ] {
        let output = case.offline(args);
        assert_refused(&output, "--output needs a text");
    }
}

/// Once a piped document reaches EOF, its JSON is just as locally checkable as `--value`.
// TEST:cli_preflight[invalid_piped_document_json_is_rejected_before_connecting]
#[test]
fn invalid_piped_document_json_is_rejected_before_connecting() {
    let case = Case::new("doc-stdin-json");
    let output =
        case.offline_with_input(&["doc", "set", "notes", "--version", "0", "--stdin"], b"{");
    assert_refused(&output, "the value is not JSON");
}

/// A document is UTF-8 JSON, unlike binary file uploads; an encoding error needs no backend to diagnose.
// TEST:cli_preflight[non_utf8_piped_documents_are_rejected_before_connecting]
#[test]
fn non_utf8_piped_documents_are_rejected_before_connecting() {
    let case = Case::new("doc-stdin-utf8");
    let output = case.offline_with_input(
        &["doc", "set", "notes", "--version", "0", "--stdin"],
        b"\xff",
    );
    assert_refused(&output, "the standard input is not UTF-8 text");
}

/// `exec` must name a program or a shell line; it does not start the machine's default shell like `run`.
// TEST:cli_preflight[exec_without_a_program_is_rejected_before_connecting]
#[test]
fn exec_without_a_program_is_rejected_before_connecting() {
    let case = Case::new("exec-no-program");
    let output = case.offline(&["exec"]);
    assert_refused(&output, "program");
}

/// A command with no program can never consume useful input, so the refusal must not wait for its producer.
// TEST:cli_preflight[exec_without_a_program_is_rejected_before_reading_stdin]
#[test]
fn exec_without_a_program_is_rejected_before_reading_stdin() {
    let case = Case::new("exec-no-program-stdin");
    let output = case.with_open_stdin(&["shell", "exec", "--stdin"]);
    assert_refused(&output, "program");
}

/// An explicitly empty upload name must be refused before a potentially slow input producer is read.
// TEST:cli_preflight[empty_put_name_is_rejected_before_reading_stdin]
#[test]
fn empty_put_name_is_rejected_before_reading_stdin() {
    let case = Case::new("put-empty-name");
    let output = case.with_open_stdin(&["shell", "put", "session/block", "--stdin", "--name", ""]);
    assert_refused(&output, "--name");
}

/// Two source flags are contradictory without resolving either choice or waiting for an execution's input.
// TEST:cli_preflight[conflicting_sources_are_rejected_before_reading_stdin]
#[test]
fn conflicting_sources_are_rejected_before_reading_stdin() {
    let case = Case::new("source-conflict-stdin");
    let address = format!("--rex={}", case.dir.join("missing.sock").display());
    let fixture = format!("--fixture={}", case.dir.join("missing.json").display());
    // Both choices are private absent paths even if a regression accidentally tries to resolve one of them.
    let output =
        case.with_open_stdin(&["shell", &fixture, &address, "exec", "--stdin", "--", "true"]);
    assert_refused(&output, "--rex");
}

/// An empty `-c` from a script must not silently select the current backend, which could be a different machine.
// TEST:cli_preflight[an_empty_connection_name_does_not_fall_back_to_current]
#[test]
fn an_empty_connection_name_does_not_fall_back_to_current() {
    let case = Case::new("empty-connection-name");
    let address = format!("--rex={}", case.dir.join("missing.sock").display());
    let saved = case
        .command(&["use", "current", &address])
        .output()
        .unwrap();
    assert!(saved.status.success(), "the private connection is saved");

    // The control proves that a current connection exists and reaches only this case's absent socket.
    let current = case.command(&["shell", "ls"]).output().unwrap();
    let current_stderr = String::from_utf8_lossy(&current.stderr);
    assert_eq!(
        current.status.code(),
        Some(1),
        "the control reaches the absent socket; stderr: {current_stderr}"
    );
    assert!(current_stderr.contains("cannot open the connection"));
    assert!(current.stdout.is_empty());
    let output = case.command(&["shell", "-c", "", "ls"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(2),
        "an explicit empty name is not an absent option; stderr: {stderr}"
    );
    assert!(output.stdout.is_empty());
    assert!(
        stderr.contains("-c") || stderr.contains("--conn") || stderr.contains("name"),
        "the diagnostic must identify the empty connection choice; stderr: {stderr}"
    );
}

/// Session discovery for `--herdr` must not hide local argument errors behind a missing-core failure (D30, D51).
// TEST:cli_preflight[herdr_discovery_does_not_hide_invalid_arguments]
#[test]
fn herdr_discovery_does_not_hide_invalid_arguments() {
    let case = Case::new("herdr-invalid-args");
    for (args, reason) in [
        (
            &["shell", "--herdr=absent", "wait", "t1", "--timeout=0"][..],
            "--timeout",
        ),
        (
            &["shell", "--herdr=absent", "run", "--size", "0x24"][..],
            "COLUMNSxROWS",
        ),
        (
            &[
                "shell",
                "--herdr=absent",
                "file",
                "edit",
                "/tmp/a",
                "--old",
                "a",
                "--old",
                "b",
                "--new",
                "c",
            ][..],
            "--old",
        ),
    ] {
        let output = case.command(args).output().unwrap();
        assert_refused(&output, reason);
    }
}

/// The same refusals hold for dogr-backend: its session is named by the flag, and a bad argument is a bad argument
/// whether or not a core of that session exists.
// TEST:cli_preflight[dogr_backend_discovery_does_not_hide_invalid_arguments]
#[test]
fn dogr_backend_discovery_does_not_hide_invalid_arguments() {
    let case = Case::new("dogr-invalid-args");
    for (args, reason) in [
        (
            &[
                "shell",
                "--dogr-backend=absent",
                "wait",
                "t1",
                "--timeout=0",
            ][..],
            "--timeout",
        ),
        (
            &[
                "shell",
                "--dogr-backend=absent",
                "history",
                "t1",
                "--limit",
                "0",
            ][..],
            "--limit",
        ),
        (
            &["shell", "--dogr-backend=absent", "history-search", "t1", ""][..],
            "the text to search for",
        ),
    ] {
        let output = case.command(args).output().unwrap();
        assert_refused(&output, reason);
    }
    // Two addresses are one too many, and the message names all three families.
    let address = format!("--rex={}", case.dir.join("missing.sock").display());
    let output = case
        .command(&["shell", "--dogr-backend=absent", &address, "ls"])
        .output()
        .unwrap();
    assert_refused(&output, "--dogr-backend");
}

/// The history commands read places in the form the pages print and refuse a bad one before any connection, whatever
/// backend is chosen: the answer is the same offline.
// TEST:cli_preflight[invalid_history_arguments_are_rejected_before_connecting]
#[test]
fn invalid_history_arguments_are_rejected_before_connecting() {
    let case = Case::new("history-args");
    for (args, reason) in [
        (
            &["history", "session/block", "--grid", "wide"][..],
            "COLUMNSxROWS",
        ),
        (
            &["history", "session/block", "--limit", "513"][..],
            "--limit",
        ),
        (
            &["history", "session/block", "--before", "x"][..],
            "SEQ.SUB",
        ),
        (
            &["history-info", "session/block", "--grid", "0x24"][..],
            "COLUMNSxROWS",
        ),
        (
            &[
                "history-copy",
                "session/block",
                "--from",
                "1",
                "--to",
                "1:2",
            ][..],
            "SEQ[.SUB]:COL",
        ),
        (
            &[
                "history-copy",
                "session/block",
                "--from",
                "1:0",
                "--to",
                "1:2",
                "--cols",
                "0",
            ][..],
            "--cols",
        ),
        (
            &["history-search", "session/block", "x", "--before", "12"][..],
            "SEQ:BYTE",
        ),
        (
            &["history-search", "session/block", "x", "--limit", "1001"][..],
            "--limit",
        ),
        (
            &["history-search", "session/block", "x", "--scan-lines", "0"][..],
            "--scan-lines",
        ),
    ] {
        let output = case.offline(args);
        assert_refused(&output, reason);
    }
    // Two places at once are clap's own refusal, and a missing cell too: both end with status 2 before a connection.
    for args in [
        &["history", "session/block", "--up", "3", "--before", "5"][..],
        &["history-copy", "session/block", "--from", "1:0"][..],
    ] {
        let output = case.offline(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "no envelope before a connection");
    }
}

/// A history read carries the terminal's text, which cannot be redacted: it is refused before any connection, while
/// the counts of `history-info` hold no text and reach the (here missing) backend.
// TEST:cli_preflight[a_history_read_cannot_be_redacted]
#[test]
fn a_history_read_cannot_be_redacted() {
    let case = Case::new("history-redact");
    let address = format!("--rex={}", case.dir.join("missing.sock").display());
    for args in [
        &["history", "session/block"][..],
        &[
            "history-copy",
            "session/block",
            "--from",
            "1:0",
            "--to",
            "1:2",
        ][..],
        &["history-search", "session/block", "x"][..],
    ] {
        let mut full = vec!["shell", "--redact", address.as_str()];
        full.extend_from_slice(args);
        let output = case.command(&full).output().unwrap();
        assert_refused(&output, "cannot be redacted");
    }
    let output = case
        .command(&[
            "shell",
            "--redact",
            &address,
            "history-info",
            "session/block",
        ])
        .output()
        .unwrap();
    // The socket is absent: the command went as far as the connection, so the status is 1 and not 2.
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A bare `--rex` flag must not look up or spawn `rex` before local argument checks run (D30, D51).
// TEST:cli_preflight[bare_rex_discovery_does_not_hide_invalid_arguments]
#[test]
fn bare_rex_discovery_does_not_hide_invalid_arguments() {
    let case = Case::new("bare-rex-invalid-args");
    let empty_bin = case.dir.join("empty-bin");
    std::fs::create_dir_all(&empty_bin).unwrap();
    let output = case
        .command(&["shell", "--rex", "exec", "--env", "NO_EQUALS", "--", "true"])
        .env("PATH", &empty_bin)
        .output()
        .unwrap();
    assert_refused(&output, "--env");
}

/// Sample sources (`--stub` and `--fixture`) have no terminals, so terminal commands must reject them before waiting
/// for standard input or opening local source files (D30, D50).
// TEST:cli_preflight[sample_sources_are_rejected_before_reading_stdin_or_files]
#[test]
fn sample_sources_are_rejected_before_reading_stdin_or_files() {
    let case = Case::new("sample-source-preflight");
    let missing_json = case.dir.join("missing.json");
    let missing_bin = case.dir.join("missing.bin");

    let stub_stdin =
        case.with_open_stdin(&["shell", "--stub", "rex", "exec", "--stdin", "--", "true"]);
    assert_refused(&stub_stdin, "no terminals");

    let fixture_stdin = case.with_open_stdin(&[
        "shell",
        "--fixture",
        missing_json.to_str().unwrap(),
        "exec",
        "--stdin",
        "--",
        "true",
    ]);
    assert_refused(&fixture_stdin, "no terminals");

    let stub_put = case
        .command(&[
            "shell",
            "--stub",
            "rex",
            "put",
            "s/b",
            "--file",
            missing_bin.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_refused(&stub_put, "no terminals");

    let stub_write = case
        .command(&[
            "shell",
            "--stub",
            "rex",
            "file",
            "write",
            "/tmp/x",
            "--from",
            missing_bin.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_refused(&stub_write, "no terminals");
}

/// A terminal command with no configured backend must report that before waiting on a piped producer (D30, D50).
// TEST:cli_preflight[missing_backend_is_rejected_before_reading_stdin]
#[test]
fn missing_backend_is_rejected_before_reading_stdin() {
    let case = Case::new("no-backend-stdin");
    let output = case.with_open_stdin(&["shell", "exec", "--stdin", "--", "true"]);
    assert_refused(&output, "no backend chosen");
}

/// Naming a saved connection that does not exist must fail before waiting on standard input (D30, D51).
// TEST:cli_preflight[unknown_saved_connection_is_rejected_before_reading_stdin]
#[test]
fn unknown_saved_connection_is_rejected_before_reading_stdin() {
    let case = Case::new("unknown-conn-stdin");
    let output = case.with_open_stdin(&["shell", "-c", "ghost", "exec", "--stdin", "--", "true"]);
    assert_refused(&output, "no saved connection");
}

/// A `null` document value would delete the document and is refused by the library without needing a backend (D39).
// TEST:cli_preflight[null_document_value_is_rejected_before_connecting]
#[test]
fn null_document_value_is_rejected_before_connecting() {
    let case = Case::new("doc-null-value");
    let output = case.offline(&["doc", "set", "notes", "--version", "0", "--value", "null"]);
    assert_refused(&output, "null");
}

/// A piped `null` document is equally invalid once EOF arrives and must be rejected before connecting (D39).
// TEST:cli_preflight[null_piped_document_is_rejected_before_connecting]
#[test]
fn null_piped_document_is_rejected_before_connecting() {
    let case = Case::new("doc-null-stdin");
    let output = case.offline_with_input(
        &["doc", "set", "notes", "--version", "0", "--stdin"],
        b"null",
    );
    assert_refused(&output, "null");
}

/// `file write` must reject a relative path without `--cwd`, an empty path or an empty `--cwd` before waiting for
/// standard input (D41, D42).
// TEST:cli_preflight[invalid_file_write_paths_are_rejected_before_reading_stdin]
#[test]
fn invalid_file_write_paths_are_rejected_before_reading_stdin() {
    let case = Case::new("file-write-path-stdin");
    let relative = case.offline_with_open_stdin(&["file", "write", "rel.txt", "--stdin"]);
    assert_refused(&relative, "is not an absolute path");

    let empty_path = case.offline_with_open_stdin(&["file", "write", "", "--stdin"]);
    assert_refused(&empty_path, "path");

    let empty_cwd =
        case.offline_with_open_stdin(&["file", "write", "rel.txt", "--cwd", "", "--stdin"]);
    assert_refused(&empty_cwd, "folder to start from cannot be empty");
}

/// A relative `file write` without `--cwd` is locally invalid and must be refused before opening `--from` (D42).
// TEST:cli_preflight[relative_file_write_is_rejected_before_opening_source_file]
#[test]
fn relative_file_write_is_rejected_before_opening_source_file() {
    let case = Case::new("file-write-rel-from");
    let missing = case.dir.join("missing.bin");
    let output = case.offline(&[
        "file",
        "write",
        "rel.txt",
        "--from",
        missing.to_str().unwrap(),
    ]);
    assert_refused(&output, "is not an absolute path");
}

/// `file edit` must reject a relative path without `--cwd`, an empty `--cwd` and an empty `--old` before connecting
/// (D41).
// TEST:cli_preflight[invalid_file_edit_paths_and_empty_old_are_rejected_before_connecting]
#[test]
fn invalid_file_edit_paths_and_empty_old_are_rejected_before_connecting() {
    let case = Case::new("file-edit-local");
    let relative = case.offline(&["file", "edit", "rel.txt", "--old", "a", "--new", "b"]);
    assert_refused(&relative, "is not an absolute path");

    let empty_cwd = case.offline(&[
        "file", "edit", "/tmp/a", "--cwd", "", "--old", "a", "--new", "b",
    ]);
    assert_refused(&empty_cwd, "folder to start from cannot be empty");

    let empty_old = case.offline(&["file", "edit", "/tmp/a", "--old", "", "--new", "b"]);
    assert_refused(&empty_old, "has an empty old text");
}

/// Reading a file with an empty path is invalid before any backend connection is attempted (D34).
// TEST:cli_preflight[empty_file_read_path_is_rejected_before_connecting]
#[test]
fn empty_file_read_path_is_rejected_before_connecting() {
    let case = Case::new("file-read-empty");
    let output = case.offline(&["file", "read", ""]);
    assert_refused(&output, "path");
}

/// A `put --name` carrying a directory separator is invalid without reading standard input (D40).
// TEST:cli_preflight[put_name_with_folder_separator_is_rejected_before_reading_stdin]
#[test]
fn put_name_with_folder_separator_is_rejected_before_reading_stdin() {
    let case = Case::new("put-name-slash-stdin");
    let output = case.offline_with_open_stdin(&["put", "s/b", "--stdin", "--name", "dir/file.txt"]);
    assert_refused(&output, "without a folder");
}

/// A `put --name` carrying a directory separator must be refused before opening `--file` (D40).
// TEST:cli_preflight[put_name_with_folder_separator_is_rejected_before_opening_file]
#[test]
fn put_name_with_folder_separator_is_rejected_before_opening_file() {
    let case = Case::new("put-name-slash-file");
    let missing = case.dir.join("missing.bin");
    let output = case.offline(&[
        "put",
        "s/b",
        "--file",
        missing.to_str().unwrap(),
        "--name",
        "../x",
    ]);
    assert_refused(&output, "without a folder");
}

/// An empty `--on` selector is always invalid and must be rejected before waiting for standard input (D38, D39, D42).
// TEST:cli_preflight[empty_on_machine_is_rejected_before_reading_stdin]
#[test]
fn empty_on_machine_is_rejected_before_reading_stdin() {
    let case = Case::new("empty-on-stdin");
    for args in [
        &["exec", "--on", "", "--stdin", "--", "true"][..],
        &["file", "write", "/tmp/x", "--on", "", "--stdin"][..],
        &[
            "doc",
            "set",
            "notes",
            "--version",
            "0",
            "--on",
            "",
            "--stdin",
        ][..],
    ] {
        let output = case.offline_with_open_stdin(args);
        assert_refused(&output, "the machine's name or id is empty");
    }
}

/// Empty machine fields, missing connection methods and mixed backend options are locally invalid on `machine add`
/// (D36).
// TEST:cli_preflight[invalid_machine_add_arguments_are_rejected_before_connecting]
#[test]
fn invalid_machine_add_arguments_are_rejected_before_connecting() {
    let case = Case::new("machine-add-local");
    let empty_name = case.offline(&["machine", "add", "", "--ssh", "me@box"]);
    assert_refused(&empty_name, "empty");

    let empty_endpoint = case.offline(&["machine", "add", "box", "--endpoint", "   "]);
    assert_refused(&empty_endpoint, "empty");

    let no_route = case.offline(&["machine", "add", "box"]);
    assert_refused(&no_route, "to reach the machine");

    let mixed = case.offline(&[
        "machine",
        "add",
        "box",
        "--ssh",
        "me@box",
        "--endpoint",
        "box.invalid",
    ]);
    assert_refused(&mixed, "endpoints belong to a Rex host");
}

/// Empty machine selectors and an empty new name on `machine rename` need no backend to reject (D36, D37).
// TEST:cli_preflight[empty_machine_selectors_and_new_names_are_rejected_before_connecting]
#[test]
fn empty_machine_selectors_and_new_names_are_rejected_before_connecting() {
    let case = Case::new("machine-empty-args");
    for args in [
        &["machine", "rm", ""][..],
        &["machine", "connect", ""][..],
        &["machine", "rename", "", "shelf"][..],
        &["machine", "rename", "box", ""][..],
    ] {
        let output = case.offline(args);
        assert_refused(&output, "empty");
    }
}

/// No backend accepts an empty terminal address; `put --stdin` must refuse it before waiting on the pipe (D30, D40).
// TEST:cli_preflight[empty_terminal_address_is_rejected_before_reading_stdin]
#[test]
fn empty_terminal_address_is_rejected_before_reading_stdin() {
    let case = Case::new("empty-terminal-stdin");
    let output = case.offline_with_open_stdin(&["put", "", "--stdin", "--name", "a.txt"]);
    assert_refused(&output, "not a terminal address");
}

/// Neither backend accepts an empty or whitespace-containing terminal address, so both can be rejected locally (D30).
// TEST:cli_preflight[empty_or_whitespace_terminal_addresses_are_rejected_before_connecting]
#[test]
fn empty_or_whitespace_terminal_addresses_are_rejected_before_connecting() {
    let case = Case::new("bad-terminal-address");
    for args in [&["get", ""][..], &["wait", "has space"][..]] {
        let output = case.offline(args);
        assert_refused(&output, "not a terminal address");
    }
}

/// `watch --count 0` must print zero worlds on sample data (`--stub` and `--fixture`), matching live watches.
// TEST:cli_preflight[watch_with_zero_count_prints_no_world_on_sample_data]
#[test]
fn watch_with_zero_count_prints_no_world_on_sample_data() {
    let case = Case::new("watch-count-zero");
    let stub = case
        .command(&["shell", "--stub", "herdr", "watch", "--count", "0"])
        .output()
        .unwrap();
    assert!(
        stub.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&stub.stderr)
    );
    assert!(
        stub.stdout.is_empty(),
        "expected no world for --count 0; got {} bytes",
        stub.stdout.len()
    );

    let world = case
        .command(&["shell", "--stub", "herdr", "world", "--json"])
        .output()
        .unwrap();
    assert!(world.status.success());
    let fixture_path = case.dir.join("world.json");
    std::fs::write(&fixture_path, &world.stdout).unwrap();
    let fixture = case
        .command(&[
            "shell",
            "--fixture",
            fixture_path.to_str().unwrap(),
            "watch",
            "--count",
            "0",
        ])
        .output()
        .unwrap();
    assert!(
        fixture.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&fixture.stderr)
    );
    assert!(
        fixture.stdout.is_empty(),
        "expected no world for fixture --count 0; got {} bytes",
        fixture.stdout.len()
    );
}

/// `dgrs use` must validate its own arguments before reporting a broken `connections.json`, and leave the broken file
/// untouched.
// TEST:cli_preflight[use_validates_arguments_before_reading_broken_connections]
#[test]
fn use_validates_arguments_before_reading_broken_connections() {
    let case = Case::new("use-broken-config");
    let path = case.dir.join("connections.json");
    let broken = b"{\"current\":";
    std::fs::write(&path, broken).unwrap();

    let contradictory = case
        .command(&["use", "--list", "--forget"])
        .output()
        .unwrap();
    assert_refused(&contradictory, "use:");

    let address = format!("--rex={}", case.dir.join("missing.sock").display());
    let bad_name = case
        .command(&["use", "Bad Name", &address])
        .output()
        .unwrap();
    assert_refused(&bad_name, "connection name");
    assert_eq!(std::fs::read(&path).unwrap(), broken);
}

/// `--ssh-config` and `--ssh-identity` apply only when saving an `ssh://` Rex address; `use` must not silently accept
/// them on `--list` or persist them on a `--herdr` connection.
// TEST:cli_preflight[use_rejects_ssh_options_without_an_ssh_rex_address]
#[test]
fn use_rejects_ssh_options_without_an_ssh_rex_address() {
    let case = Case::new("use-stray-ssh");
    let list = case
        .command(&["use", "--list", "--ssh-config", "/tmp/c"])
        .output()
        .unwrap();
    assert_refused(&list, "apply only when saving an ssh:// Rex address");

    let herdr = case
        .command(&["use", "lab", "--herdr", "--ssh-config", "/tmp/c"])
        .output()
        .unwrap();
    assert_refused(&herdr, "apply only to an ssh:// Rex address");
    assert!(!case.dir.join("connections.json").exists());
}

/// `dgrs bench run` must validate sample counts, scale pane lists and probe paths before connecting to a backend.
// TEST:cli_preflight[bench_run_validates_plan_arguments_before_connecting]
#[test]
fn bench_run_validates_plan_arguments_before_connecting() {
    let case = Case::new("bench-plan-args");
    let address = format!("--rex={}", case.dir.join("missing.sock").display());
    for (args, reason) in [
        (
            &[
                "bench",
                "run",
                "echo_latency",
                "--samples",
                "0",
                &address,
                "--allow-attach",
            ][..],
            "sample",
        ),
        (
            &[
                "bench",
                "run",
                "scale",
                "--panes",
                "0",
                &address,
                "--allow-attach",
            ][..],
            "between 1 and 64",
        ),
        (
            &[
                "bench",
                "run",
                "scale",
                "--panes",
                "4,4",
                &address,
                "--allow-attach",
            ][..],
            "twice",
        ),
        (
            &[
                "bench",
                "run",
                "echo_latency",
                "--probe-path",
                "bad'path",
                &address,
                "--allow-attach",
            ][..],
            "quote",
        ),
    ] {
        let output = case.command(args).output().unwrap();
        assert_refused(&output, reason);
    }
}

/// `dgrs bench run` must check `--allow-attach`, `--backend` conflicts and `--transport ssh` before probing a `--herdr`
/// socket on disk.
// TEST:cli_preflight[bench_run_validates_target_flags_before_discovering_herdr]
#[test]
fn bench_run_validates_target_flags_before_discovering_herdr() {
    let case = Case::new("bench-herdr-flags");
    for (args, reason) in [
        (
            &["bench", "run", "echo_latency", "--herdr=absent"][..],
            "--allow-attach",
        ),
        (
            &[
                "bench",
                "run",
                "echo_latency",
                "--herdr=absent",
                "--backend",
                "herdr",
            ][..],
            "--backend",
        ),
        (
            &[
                "bench",
                "run",
                "transport",
                "--transport",
                "ssh",
                "--herdr=absent",
            ][..],
            "--transport ssh",
        ),
    ] {
        let output = case.command(args).output().unwrap();
        assert_refused(&output, reason);
    }
}

/// An invalid `--use` connection name on `dgrs scratch start` is a usage error even when no config directory is set in
/// the environment.
// TEST:cli_preflight[scratch_start_validates_use_name_before_requiring_config_dir]
#[test]
fn scratch_start_validates_use_name_before_requiring_config_dir() {
    let case = Case::new("scratch-bad-use-no-home");
    let output = case
        .command(&[
            "scratch", "start", "herdr", "--hc", "/bin/sh", "--use", "Bad Name",
        ])
        .env_remove("DGRS_CONFIG_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .output()
        .unwrap();
    assert_refused(&output, "connection name");
}

/// Passing `--rex-program` for `scratch start herdr` or `--hc` for `scratch start rex` is a flag mismatch and must be
/// rejected with status 2 instead of being ignored.
// TEST:cli_preflight[scratch_start_rejects_program_flag_for_the_other_backend]
#[test]
fn scratch_start_rejects_program_flag_for_the_other_backend() {
    let case = Case::new("scratch-wrong-program-flag");
    let herdr_with_rex = case
        .command(&["scratch", "start", "herdr", "--rex-program", "/bin/sh"])
        .output()
        .unwrap();
    assert_refused(
        &herdr_with_rex,
        "--rex-program belongs to `scratch start rex`",
    );

    let rex_with_hc = case
        .command(&["scratch", "start", "rex", "--hc", "/bin/sh"])
        .output()
        .unwrap();
    assert_refused(&rex_with_hc, "--hc belongs to `scratch start herdr`");
}

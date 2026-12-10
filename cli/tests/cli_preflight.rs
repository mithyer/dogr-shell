//! Black-box regression cases for checks that must precede backend connections or reads of local input.
//!
//! These are ordinary tests, not ignored tests or assertions of today's wrong behavior. Design sections 11.2 and
//! 11.3 record the first round and its follow-up. Each case has private configuration and missing sockets or
//! conflicting source flags; no running backend is used.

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

    /// Builds a child process with only this case's connection configuration.
    ///
    /// * `args` - the complete command line, including `shell` when it is needed.
    ///
    /// Returns the unstarted process; no shell or user's terminal is involved.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dgr"));
        command
            .args(args)
            .env("DGR_CONFIG_DIR", &self.dir)
            .env_remove("DGR_BACKEND");
        command
    }

    /// Runs a backend command against a socket that cannot exist outside this case's folder.
    ///
    /// * `args` - the words after `dgr shell --rex=...`.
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
    /// * `args` - the words after `dgr shell --rex=...`.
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

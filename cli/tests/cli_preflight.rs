//! Black-box regression cases for checks that must precede backend connections or reads of local input.
//!
//! These are ordinary tests, not ignored tests or assertions of today's wrong behavior. The known failures are
//! recorded in design section 11.2. Every backend address points to a missing socket in a private test folder.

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

    /// Runs a command while its input pipe stays open and empty, as a producer that has not sent data yet.
    ///
    /// * `args` - the complete command line, including `shell` and `--redact`.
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
            "--redact must be refused without waiting for stdin; the child was killed after 3 seconds"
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

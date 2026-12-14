//! Finding and starting the Rex server of this computer (`rex::local`) against a fake `rex`: a shell script that prints
//! what the real program prints, so the tests need no server. The real program is checked by the CLI's live tests.
#![cfg(all(unix, feature = "rex"))]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dogr_shell::rex::local::{find_program, local_socket, start_server};
use dogr_shell::{ActionRequired, CancelToken, ErrorKind};

/// A hand-written answer of `rex server status --json`, cut down to the fields the library reads.
const STATUS: &str = r#"{"endpoint": "unix:///tmp/dst-fake/rex/server.sock", "listeners": [{"transport": "unix", "addresses": ["/tmp/dst-fake/rex/server.sock"], "primary": true}]}"#;

/// A scratch folder under `/tmp`, removed when dropped. It also holds the lock that lets only one test of this file
/// run at a time (the second field).
///
/// Why one at a time: a test writes a script and runs it at once, while another test of the same process may start
/// a program in a second thread. A program that is being started has a copy of every open file of the process until
/// it calls `exec`; if that copy holds the script's write handle at the moment this test runs the script, Linux
/// refuses with "Text file busy" and the test fails for no reason of its own (seen on CI as a start that ended in
/// `Transport` instead of `Timeout` or `Cancelled`). The tests are short, so running them in turn costs about a second.
struct Scratch(
    PathBuf,
    // Never read: the guard is kept so that the lock is released only when the test ends.
    #[allow(dead_code)] MutexGuard<'static, ()>,
);

impl Scratch {
    /// Makes a new folder, after the previous test of this file has finished.
    fn new() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        static SERIAL: Mutex<()> = Mutex::new(());
        // A test that failed leaves the lock poisoned; the next test must still run.
        let guard = SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = PathBuf::from(format!(
            "/tmp/dst-local-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Scratch(path, guard)
    }

    /// Writes an executable script (or, with `mode`, a file of that mode) named `name` and returns its path.
    fn script(&self, name: &str, body: &str, mode: u32) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const TIME: Duration = Duration::from_secs(10);

#[test]
fn the_status_names_the_local_socket() {
    let scratch = Scratch::new();
    // The fake checks what it was asked and that asking cannot start a server.
    let rex = scratch.script(
        "rex",
        &format!(
            "[ \"$*\" = \"server status --json\" ] && [ \"$REX_AUTOSTART\" = 0 ] || exit 9\ncat <<'EOF'\n{STATUS}\nEOF"
        ),
        0o755,
    );
    let socket = local_socket(&rex, TIME, None).unwrap();
    assert_eq!(socket, PathBuf::from("/tmp/dst-fake/rex/server.sock"));
}

#[test]
fn a_socket_path_with_a_space_comes_back_plain() {
    // What the real Rex 1.0.1 printed on macOS (2026-12-11): the endpoint is a URL with `%20`, the listener is plain.
    // Handing the encoded text on made every connection fail with "entity not found".
    let scratch = Scratch::new();
    let status = r#"{"endpoint": "unix:///tmp/dst%20fake/Application%20Support/rex/server.sock", "listeners": [{"transport": "unix", "addresses": ["/tmp/dst fake/Application Support/rex/server.sock"], "primary": true}]}"#;
    let rex = scratch.script("rex", &format!("cat <<'EOF'\n{status}\nEOF"), 0o755);
    let socket = local_socket(&rex, TIME, None).unwrap();
    assert_eq!(
        socket,
        PathBuf::from("/tmp/dst fake/Application Support/rex/server.sock")
    );
}

#[test]
fn no_server_running_is_not_found() {
    let scratch = Scratch::new();
    let rex = scratch.script(
        "rex",
        "echo 'rex: the server is not running' >&2\nexit 1",
        0o755,
    );
    let error = local_socket(&rex, TIME, None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);
    assert!(error.message.contains("no Rex server"), "{}", error.message);
}

#[test]
fn another_failure_is_a_transport_error_without_the_programs_words() {
    let scratch = Scratch::new();
    let rex = scratch.script(
        "rex",
        "echo 'secret detail /Users/someone' >&2\nexit 3",
        0o755,
    );
    let error = local_socket(&rex, TIME, None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Transport);
    assert!(error.message.contains("exit status 3"), "{}", error.message);
    assert!(!error.message.contains("secret"), "{}", error.message);
}

#[test]
fn an_answer_that_is_not_json_is_a_protocol_error() {
    let scratch = Scratch::new();
    let rex = scratch.script("rex", "echo 'not json'", 0o755);
    let error = local_socket(&rex, TIME, None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
}

#[test]
fn a_server_with_no_unix_socket_is_refused() {
    let scratch = Scratch::new();
    let rex = scratch.script("rex", "echo '{\"endpoint\": \"tcp://127.0.0.1:1\"}'", 0o755);
    let error = local_socket(&rex, TIME, None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert_eq!(error.action, Some(ActionRequired::Incompatible));
}

#[test]
fn a_slow_program_times_out() {
    let scratch = Scratch::new();
    let rex = scratch.script("rex", "exec sleep 30", 0o755);
    let started = Instant::now();
    let error = local_socket(&rex, Duration::from_millis(300), None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(
        error.message.contains("rex server status"),
        "{}",
        error.message
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_cancelled_question_ends_at_once() {
    let scratch = Scratch::new();
    let rex = scratch.script("rex", "exec sleep 30", 0o755);
    let token = CancelToken::new();
    token.cancel();
    let started = Instant::now();
    let error = local_socket(&rex, TIME, Some(&token)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// A fake `rex` that behaves like a computer with no server until `rex server start` runs: `server start` leaves a
/// marker file next to the script, and `server status --json` answers only once the marker is there.
fn fake_with_start(scratch: &Scratch) -> PathBuf {
    scratch.script(
        "rex",
        &format!(
            "D=$(dirname \"$0\")\ncase \"$*\" in\n\
             \"server start\") : > \"$D/started\"; exit 0 ;;\n\
             \"server status --json\") [ -e \"$D/started\" ] || {{ echo 'rex: the server is not running' >&2; exit 1; }}\n\
             cat <<'EOF'\n{STATUS}\nEOF\n;;\n\
             *) exit 9 ;;\nesac"
        ),
        0o755,
    )
}

#[test]
fn start_runs_server_start_then_asks_for_the_socket() {
    let scratch = Scratch::new();
    let rex = fake_with_start(&scratch);
    // Before the start the fake says that no server runs.
    assert_eq!(
        local_socket(&rex, TIME, None).unwrap_err().kind,
        ErrorKind::NotFound
    );
    let socket = start_server(&rex, TIME, None).unwrap();
    assert_eq!(socket, PathBuf::from("/tmp/dst-fake/rex/server.sock"));
    assert!(scratch.0.join("started").exists());
    // A second start is harmless and gives the same answer.
    assert_eq!(start_server(&rex, TIME, None).unwrap(), socket);
}

#[test]
fn a_start_that_leaves_no_server_is_not_found() {
    let scratch = Scratch::new();
    // `server start` succeeds but the server is gone again when it is asked.
    let rex = scratch.script(
        "rex",
        "[ \"$*\" = \"server start\" ] && exit 0\necho 'rex: the server is not running' >&2\nexit 1",
        0o755,
    );
    let error = start_server(&rex, TIME, None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);
}

#[test]
fn a_failed_start_is_a_transport_error_without_the_programs_words() {
    let scratch = Scratch::new();
    let rex = scratch.script(
        "rex",
        "echo 'secret detail /Users/someone' >&2\nexit 3",
        0o755,
    );
    let error = start_server(&rex, TIME, None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Transport);
    assert!(
        error.message.contains("rex server start"),
        "{}",
        error.message
    );
    assert!(error.message.contains("exit status 3"), "{}", error.message);
    assert!(!error.message.contains("secret"), "{}", error.message);
}

#[test]
fn a_slow_start_times_out() {
    let scratch = Scratch::new();
    let rex = scratch.script("rex", "exec sleep 30", 0o755);
    let started = Instant::now();
    let error = start_server(&rex, Duration::from_millis(300), None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Timeout, "{}", error.message);
    assert!(
        error.message.contains("rex server start"),
        "{}",
        error.message
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_cancelled_start_ends_at_once() {
    let scratch = Scratch::new();
    let rex = scratch.script("rex", "exec sleep 30", 0o755);
    let token = CancelToken::new();
    token.cancel();
    let started = Instant::now();
    let error = start_server(&rex, TIME, Some(&token)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled, "{}", error.message);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_missing_program_cannot_start() {
    let scratch = Scratch::new();
    let error = start_server(&scratch.0.join("no-such-rex"), TIME, None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Transport);
    assert_eq!(error.action, Some(ActionRequired::BackendMissing));
}

#[test]
fn a_missing_program_is_reported() {
    let scratch = Scratch::new();
    let error = local_socket(&scratch.0.join("no-such-rex"), TIME, None).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Transport);
    assert_eq!(error.action, Some(ActionRequired::BackendMissing));
    // The message names the kind of failure, not the path.
    assert!(!error.message.contains("no-such-rex"), "{}", error.message);
}

#[test]
fn the_program_is_looked_for_in_path_and_in_local_bin() {
    let scratch = Scratch::new();
    let first = scratch.0.join("first");
    let second = scratch.0.join("second");
    let home = scratch.0.join("home");
    for dir in [&first, &second, &home.join(".local/bin")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let path_var = std::env::join_paths([&first, &second]).unwrap();

    // Nothing anywhere.
    assert_eq!(find_program(Some(&path_var), Some(&home)), None);
    // A file that cannot be run is passed over, and so is a folder named rex.
    std::fs::write(first.join("rex"), "x").unwrap();
    std::fs::set_permissions(first.join("rex"), std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::create_dir_all(second.join("rex")).unwrap();
    assert_eq!(find_program(Some(&path_var), Some(&home)), None);
    // The personal folder is the last place.
    let personal = home.join(".local/bin/rex");
    std::fs::write(&personal, "x").unwrap();
    std::fs::set_permissions(&personal, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        find_program(Some(&path_var), Some(&home)),
        Some(personal.clone())
    );
    assert_eq!(find_program(None, Some(&home)), Some(personal));
    // PATH comes first.
    let in_path = scratch.script("first/rex", "true", 0o755);
    assert_eq!(find_program(Some(&path_var), Some(&home)), Some(in_path));
    // No home and no PATH: nowhere to look.
    assert_eq!(find_program(None, None), None);
}

//! The Rex tunnel (`rex::tunnel`) against a fake `ssh`: a shell script that stands in for the program, so the tests
//! need no network and no server. The fake records the arguments it was given, prints what a real `ssh` or `rex`
//! would, and a test thread binds the local socket the way a real `ssh -L` does.
//!
//! The real thing is checked in `tests/rex_ssh_live.rs` against a scratch `sshd`.
#![cfg(all(unix, feature = "rex"))]

use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use dogr_shell::rex::{RemoteSocket, SshTunnel, TunnelOptions};
use dogr_shell::ssh::{SshOptions, SshTarget};
use dogr_shell::transport::Spawner;
use dogr_shell::{ActionRequired, CancelToken, ErrorKind};

/// A hand-written answer of `rex server status --json`.
const STATUS: &str = r#"{"endpoint": "unix:///remote/rex/server.sock", "listeners": [{"transport": "unix", "addresses": ["/remote/rex/server.sock"], "primary": true}]}"#;

/// A scratch folder under `/tmp` (the path of a Unix socket must stay short), removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    /// Makes a new folder.
    fn new() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = PathBuf::from(format!(
            "/tmp/dst-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    /// A file inside the folder.
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// The names of the tunnel folders that exist now.
    fn tunnel_folders(&self) -> Vec<String> {
        std::fs::read_dir(&self.0)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("dogr-shell-ssh-"))
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An `ssh` that is a shell script: the library's arguments arrive as `$1`, `$2` and so on.
struct FakeSsh {
    /// The script text.
    script: String,
}

impl Spawner for FakeSsh {
    fn command(&self, _program: &Path) -> Command {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(&self.script).arg("fake-ssh");
        command
    }
}

/// Options that run `script` instead of `ssh`, with the tunnel folders made in `scratch`.
fn options(scratch: &Scratch, script: String) -> TunnelOptions {
    TunnelOptions {
        ssh: SshOptions {
            spawner: Arc::new(FakeSsh { script }),
            ..SshOptions::default()
        },
        socket_dir: scratch.0.clone(),
        remote: RemoteSocket::Path("/remote/rex/server.sock".into()),
        discover_timeout: Duration::from_secs(10),
        open_timeout: Duration::from_secs(10),
        cancel: None,
    }
}

fn target() -> SshTarget {
    SshTarget::parse("alice@box.example:2222").unwrap()
}

/// A script that fails like `ssh` does: a text on the error output and an exit status.
fn failing(stderr: &str, status: i32) -> String {
    format!("echo '{stderr}' >&2; exit {status}")
}

/// A script that records its arguments, answers the status question, and for the forward writes its own pid and
/// waits (the pid of the `sleep` that replaces the shell).
fn recording(scratch: &Scratch) -> String {
    format!(
        r#"{{ echo "--run--"; printf '%s\n' "$@"; }} >> '{log}'
for a in "$@"; do last="$a"; done
case "$last" in
  *"rex server status"*) printf '%s' '{STATUS}'; exit 0;;
esac
echo $$ > '{pid}'
exec sleep 30"#,
        log = scratch.file("argv.log").display(),
        pid = scratch.file("ssh.pid").display(),
    )
}

/// Plays the part of `ssh -L`: waits for the tunnel's private folder to appear in `dir`, binds the socket in it and
/// keeps the listener (and its accepted connections) alive until the returned handle is joined.
///
/// Returns the thread; it yields the listener's folder.
fn bind_when_ready(dir: &Path) -> std::thread::JoinHandle<(UnixListener, PathBuf)> {
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let found = std::fs::read_dir(&dir).unwrap().flatten().find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("dogr-shell-ssh-")
            });
            if let Some(entry) = found {
                let socket = entry.path().join("s");
                let listener = UnixListener::bind(&socket).expect("bind the local socket");
                return (listener, socket);
            }
            assert!(Instant::now() < end, "the tunnel never made its folder");
            std::thread::sleep(Duration::from_millis(10));
        }
    })
}

/// Reads the fake ssh's record once it holds at least `runs` runs, or when five seconds have passed.
///
/// # Parameters
/// - `scratch`: the test's scratch folder.
/// - `runs`: how many `--run--` records to wait for.
///
/// # Returns
/// The record as it is at the end of the wait.
// TEST:rex_tunnel[the_forward_opens_and_closes]
fn wait_for_runs(scratch: &Scratch, runs: usize) -> String {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let log = std::fs::read_to_string(scratch.file("argv.log")).unwrap_or_default();
        if log.matches("--run--\n").count() >= runs || Instant::now() >= end {
            return log;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether a process with this pid is running.
fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn the_forward_opens_and_closes() {
    let scratch = Scratch::new();
    let mut opts = options(&scratch, recording(&scratch));
    opts.remote = RemoteSocket::Discover;
    let binder = bind_when_ready(&scratch.0);
    let tunnel = Arc::new(SshTunnel::open(&target(), &opts).expect("open the forward"));
    let (listener, socket) = binder.join().unwrap();
    // The status question gave the socket on the other computer.
    assert_eq!(tunnel.remote_socket(), "/remote/rex/server.sock");
    assert_eq!(tunnel.local_socket(), socket);
    assert!(tunnel.is_up());

    // The two runs: first the question (no forward, forwards cleared), then the forward.
    // The tunnel is up as soon as the local socket answers, which the test's binder makes happen as soon as the
    // folder exists, so the fake ssh of the forward may not have written its own record yet: wait for it.
    let log = wait_for_runs(&scratch, 2);
    let runs: Vec<Vec<&str>> = log
        .split("--run--\n")
        .filter(|r| !r.is_empty())
        .map(|r| r.lines().collect())
        .collect();
    assert_eq!(runs.len(), 2, "{log}");
    let (status, forward) = (&runs[0], &runs[1]);
    assert!(status.contains(&"ClearAllForwardings=yes"), "{status:?}");
    assert!(!status.contains(&"-L"), "{status:?}");
    assert!(
        status
            .last()
            .unwrap()
            .contains("REX_AUTOSTART=0 rex server status --json"),
        "{status:?}"
    );
    assert_eq!(
        &status[status.len() - 3..status.len() - 1],
        ["--", "alice@box.example"]
    );
    assert!(forward.contains(&"ExitOnForwardFailure=yes"), "{forward:?}");
    assert!(
        forward.contains(&"StreamLocalBindUnlink=yes"),
        "{forward:?}"
    );
    assert!(forward.contains(&"StreamLocalBindMask=0177"), "{forward:?}");
    assert!(!forward.contains(&"ClearAllForwardings=yes"), "{forward:?}");
    let at = forward.iter().position(|a| *a == "-L").expect("-L");
    assert_eq!(
        forward[at + 1],
        format!("{}:/remote/rex/server.sock", socket.display())
    );
    assert_eq!(
        &forward[forward.len() - 3..],
        ["--", "alice@box.example", "cat"]
    );
    assert!(forward.contains(&"2222"), "{forward:?}");

    // The dialer reaches the local socket.
    let dialer = tunnel.dialer();
    let accepted = std::thread::spawn(move || listener.accept().map(|_| ()));
    let transport = dialer.dial().expect("dial while the forward is up");
    let parts = transport.open().expect("connect to the local socket");
    accepted
        .join()
        .unwrap()
        .expect("the listener saw the connection");
    parts.closer.close();

    // Closing ends ssh, removes the socket and its folder, and the dialer refuses from then on.
    let pid: u32 = std::fs::read_to_string(scratch.file("ssh.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(pid));
    tunnel.close();
    tunnel.close();
    assert!(!tunnel.is_up());
    assert!(!socket.exists());
    assert!(scratch.tunnel_folders().is_empty());
    let end = Instant::now() + Duration::from_secs(5);
    while alive(pid) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(pid), "ssh is still running after close");
    let error = dialer.dial().err().expect("a closed forward is not dialed");
    assert_eq!(error.kind(), std::io::ErrorKind::NotConnected);
}

#[test]
fn dropping_the_tunnel_cleans_up() {
    let scratch = Scratch::new();
    let opts = options(&scratch, recording(&scratch));
    let binder = bind_when_ready(&scratch.0);
    let tunnel = SshTunnel::open(&target(), &opts).expect("open the forward");
    let (_listener, socket) = binder.join().unwrap();
    assert!(socket.exists());
    drop(tunnel);
    assert!(!socket.exists());
    assert!(scratch.tunnel_folders().is_empty());
}

#[test]
fn a_failed_login_is_classified() {
    let scratch = Scratch::new();
    for (stderr, status, kind, action) in [
        (
            "alice@box.example: Permission denied (publickey).",
            255,
            ErrorKind::Transport,
            Some(ActionRequired::AuthFailed),
        ),
        (
            "Host key verification failed.",
            255,
            ErrorKind::Transport,
            Some(ActionRequired::HostKey),
        ),
        (
            "ssh: connect to host box.example port 2222: Connection refused",
            255,
            ErrorKind::Transport,
            Some(ActionRequired::Unreachable),
        ),
    ] {
        let opts = options(&scratch, failing(stderr, status));
        let error = SshTunnel::open(&target(), &opts).err().expect(stderr);
        assert_eq!(
            (error.kind, error.action.clone()),
            (kind, action),
            "{stderr}"
        );
        // A failed attempt leaves no folder behind.
        assert!(scratch.tunnel_folders().is_empty());
    }
}

#[test]
fn the_status_question_has_typed_answers() {
    let scratch = Scratch::new();
    let discover = |script: String| {
        let mut opts = options(&scratch, script);
        opts.remote = RemoteSocket::Discover;
        SshTunnel::open(&target(), &opts).err().expect("an error")
    };
    // `rex` itself says no server answers.
    let error = discover(failing("Error: rex server is not running", 1));
    assert_eq!(error.kind, ErrorKind::NotFound);
    assert_eq!(error.action, None);
    // The program is not on that computer.
    let error = discover(failing("sh: rex: command not found", 127));
    assert_eq!(error.kind, ErrorKind::NotFound);
    assert_eq!(error.action, Some(ActionRequired::BackendMissing));
    // ssh's own failure.
    let error = discover(failing("Permission denied (publickey).", 255));
    assert_eq!(error.action, Some(ActionRequired::AuthFailed));
    // An old `rex` that prints no JSON.
    let error = discover("echo 'unknown flag: --json'; exit 0".into());
    assert_eq!(error.kind, ErrorKind::Protocol);
    // A server that listens on TCP only.
    let error = discover(
        r#"printf '%s' '{"endpoint": "tcp://127.0.0.1:7000", "listeners": [{"transport": "tcp", "addresses": ["127.0.0.1:7000"]}]}'"#
            .into(),
    );
    assert_eq!(error.action, Some(ActionRequired::Incompatible));
    assert!(scratch.tunnel_folders().is_empty());
}

#[test]
fn a_slow_login_times_out() {
    let scratch = Scratch::new();
    let script = format!(
        "echo $$ > '{}'; exec sleep 30",
        scratch.file("ssh.pid").display()
    );
    let mut opts = options(&scratch, script);
    opts.open_timeout = Duration::from_millis(300);
    let started = Instant::now();
    let error = SshTunnel::open(&target(), &opts).err().expect("a timeout");
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5));
    // The process was killed and the folder removed.
    let pid: u32 = std::fs::read_to_string(scratch.file("ssh.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!alive(pid), "ssh is still running");
    assert!(scratch.tunnel_folders().is_empty());
}

#[test]
fn a_slow_answer_times_out() {
    let scratch = Scratch::new();
    let mut opts = options(&scratch, "exec sleep 30".into());
    opts.remote = RemoteSocket::Discover;
    opts.discover_timeout = Duration::from_millis(300);
    let started = Instant::now();
    let error = SshTunnel::open(&target(), &opts).err().expect("a timeout");
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_cancel_stops_the_wait() {
    let scratch = Scratch::new();
    for discover in [false, true] {
        let mut opts = options(&scratch, "exec sleep 30".into());
        if discover {
            opts.remote = RemoteSocket::Discover;
        }
        let token = CancelToken::new();
        opts.cancel = Some(token.clone());
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            token.cancel();
        });
        let started = Instant::now();
        let error = SshTunnel::open(&target(), &opts).err().expect("cancelled");
        canceller.join().unwrap();
        assert_eq!(error.kind, ErrorKind::Cancelled, "discover={discover}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "discover={discover}"
        );
        assert!(scratch.tunnel_folders().is_empty());
    }
}

#[test]
fn values_ssh_cannot_take_are_refused() {
    let scratch = Scratch::new();
    for path in ["relative.sock", "/a:b", "/a\nb", ""] {
        let mut opts = options(&scratch, "exit 0".into());
        opts.remote = RemoteSocket::Path(path.into());
        let error = SshTunnel::open(&target(), &opts).err().expect(path);
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{path:?}");
    }
    // A folder for the socket whose path is too long for a Unix socket, or has the forward's separator in it.
    for name in ["x".repeat(90), "a:b".to_owned()] {
        let long = scratch.file(&name);
        std::fs::create_dir_all(&long).unwrap();
        let mut opts = options(&scratch, "exit 0".into());
        opts.socket_dir = long.clone();
        let error = SshTunnel::open(&target(), &opts).err().expect(&name);
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{name}");
        assert_eq!(
            std::fs::read_dir(&long).unwrap().count(),
            0,
            "a folder was left in {name}"
        );
    }
}

#[test]
fn a_missing_ssh_program_is_reported() {
    let scratch = Scratch::new();
    let opts = TunnelOptions {
        ssh: SshOptions {
            program: PathBuf::from("/nonexistent/dogr-shell-no-ssh"),
            ..SshOptions::default()
        },
        socket_dir: scratch.0.clone(),
        remote: RemoteSocket::Path("/remote/rex/server.sock".into()),
        ..TunnelOptions::default()
    };
    let error = SshTunnel::open(&target(), &opts).err().expect("no ssh");
    assert_eq!(error.kind, ErrorKind::Transport);
    assert_eq!(error.action, Some(ActionRequired::BackendMissing));
    assert!(scratch.tunnel_folders().is_empty());
}

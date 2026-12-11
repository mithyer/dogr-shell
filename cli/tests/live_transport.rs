//! The scratch `sshd` of the transport measurements, with real backends (design D48).
//!
//! The tests are ignored by default because they need the programs of real backends and a working `sshd`. Run them with:
//!
//! ```text
//! DOGR_SHELL_HC=/path/to/hc DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" \
//!     cargo test -p dogr-shell-cli --test live_transport -- --ignored --test-threads=1
//! ```
//!
//! Each test starts a scratch backend and a scratch `sshd` of its own, forwards the backend's socket through the real
//! `ssh`, and checks at the end that no process and no `/tmp/dgr-` folder is left. Nothing here touches a running
//! herdr-core, Rex server or `sshd`, or the owner's `~/.ssh`.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use dogr_shell_cli::instance::{HC_VARIABLE, REX_VARIABLE, Scratch, resolve_program};
use dogr_shell_cli::source::{RexAddress, Source};
use dogr_shell_cli::sshd::ScratchSshd;

/// The folders under `/tmp` that start with `dgr-`: what a scratch instance leaves when it is not removed.
fn scratch_folders() -> BTreeSet<String> {
    std::fs::read_dir("/tmp")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("dgr-"))
                .collect()
        })
        .unwrap_or_default()
}

/// The socket a scratch backend listens on.
///
/// * `scratch` - the instance.
fn socket_of(scratch: &Scratch) -> PathBuf {
    match scratch.source() {
        Source::Socket(path) | Source::Rex(RexAddress::Unix(path)) => path.clone(),
        other => panic!("a scratch instance has a socket, not {other:?}"),
    }
}

/// Waits until a condition holds.
///
/// * `what` - what is waited for, for the failure message.
/// * `condition` - the condition.
fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

/// The server forwards a backend's socket through a real `ssh` login, ending its logins ends the forward at once (and
/// only the forward), a new forward works afterwards, and nothing is left behind.
// TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
#[test]
#[ignore = "needs a herdr-core or Rex program and sshd"]
fn the_scratch_sshd_forwards_a_socket_and_is_cut() {
    let before = scratch_folders();
    for (variable, what, rex) in [(HC_VARIABLE, "hc", false), (REX_VARIABLE, "rex", true)] {
        let Ok(program) = resolve_program(None, variable, what) else {
            eprintln!("skipped {what}: {variable} is not set");
            continue;
        };
        let mut scratch = if rex {
            Scratch::start_rex(&program)
        } else {
            Scratch::start_herdr(&program)
        }
        .expect("a scratch backend starts");
        let mut sshd = ScratchSshd::start().expect("the scratch sshd starts");
        let forward = sshd.forward();
        let socket = socket_of(&scratch);

        let tunnel = forward
            .open_tunnel(&socket)
            .expect("the forward opens through the real ssh");
        assert!(tunnel.is_up());
        // The forward reaches the backend: its local end accepts a connection.
        UnixStream::connect(tunnel.local_socket().expect("the forward ends in a socket"))
            .expect("the local end of the forward accepts");

        // The logins are looked up first, then ended; the forward notices within a moment.
        let logins = forward.logins();
        assert!(!logins.is_empty(), "an open forward has a login");
        assert!(forward.cut(&logins) > 0);
        wait_until("the cut forward to be seen as down", || !tunnel.is_up());
        // The backend itself was not touched: a direct connection still works, and the server takes new logins.
        UnixStream::connect(&socket).expect("the backend still listens");
        let again = forward.open_tunnel(&socket).expect("a new forward opens");
        assert!(again.is_up());
        UnixStream::connect(again.local_socket().expect("the forward ends in a socket"))
            .expect("the new forward accepts");

        tunnel.close();
        again.close();
        assert_eq!(sshd.shutdown(), Vec::<u32>::new(), "no login is left");
        assert_eq!(scratch.shutdown(), Vec::<u32>::new(), "no backend is left");
        drop(sshd);
        drop(scratch);
    }
    assert_eq!(scratch_folders(), before, "no scratch folder is left");
}

/// Both backends are used through a forward the way they are on a person's other computer: the route says two hops, the
/// world arrives, a shell starts and stops, and closing the connection ends the forward with it.
// TEST:live_transport[a_backend_is_used_through_a_forward]
#[test]
#[ignore = "needs a herdr-core or Rex program and sshd"]
fn a_backend_is_used_through_a_forward() {
    use dogr_shell::BackendKind;
    use dogr_shell_cli::live::{self, Route};
    let before = scratch_folders();
    for (variable, what, rex) in [(HC_VARIABLE, "hc", false), (REX_VARIABLE, "rex", true)] {
        let Ok(program) = resolve_program(None, variable, what) else {
            eprintln!("skipped {what}: {variable} is not set");
            continue;
        };
        let mut scratch = if rex {
            Scratch::start_rex(&program)
        } else {
            Scratch::start_herdr(&program)
        }
        .expect("a scratch backend starts");
        let mut sshd = ScratchSshd::start().expect("the scratch sshd starts");
        let forward = sshd.forward();

        let connection = live::open_forwarded(scratch.source(), &forward)
            .expect("the backend opens through the forward");
        assert_eq!(connection.route(), Route::SSH_FORWARD);
        assert_eq!(connection.route().hops, 2);
        let world = live::snapshot(&*connection).expect("a world arrives through the forward");
        assert_eq!(
            world.backend.kind,
            if rex {
                BackendKind::Rex
            } else {
                BackendKind::Herdr
            }
        );
        let terminal = live::start_shell(&*connection, dogr_shell::Size { cols: 80, rows: 24 })
            .expect("a shell starts through the forward");
        connection
            .stop(&terminal, live::call())
            .expect("the shell stops");
        // Closing the connection ends the forward: the server has no login left, and no forward folder remains.
        connection.close();
        wait_until("the forward's login to end", || forward.logins().is_empty());
        assert_eq!(sshd.shutdown(), Vec::<u32>::new(), "no login is left");
        assert_eq!(scratch.shutdown(), Vec::<u32>::new(), "no backend is left");
        drop(sshd);
        drop(scratch);
    }
    assert_eq!(scratch_folders(), before, "no scratch folder is left");
}
